//! 文档会话、设置持久化、草稿自动恢复、磁盘冲突检测与图片暂存。

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result};
use gpui::{AnyView, Context, Entity, Subscription, Task};
use pumice_core::{Document, DocumentSavePoint, EditOptions, MarkdownOptions};
use pumice_storage::{
    Draft, ImageSettings, MAX_RECENT_FILES, Settings, Store, clipboard_image_filename_with_ext,
    copy_image_typora, disk_hash, extract_front_matter_yaml, format_image_reference_with_yaml,
    image_alt_from_name, is_path_directly_in_dir, save_bytes_image_typora, write_document,
};

/// 单次已落盘（目标目录或 `draft-assets`）的图片插入结果。
pub struct InsertedPicture {
    pub target: String,
    pub alt: String,
    pub warning: Option<String>,
}

/// 本地图片插入前的规划结果（决定直接引用、立刻复制，或弹窗确认创建目录）。
pub enum LocalImagePlan {
    DirectReference {
        target: String,
        alt: String,
        warning: Option<String>,
    },
    CopyNow {
        target_dir: PathBuf,
        alt: String,
        warning: Option<String>,
    },
    NeedsCreateDir {
        target_dir: PathBuf,
        fallback_target: String,
        alt: String,
        warning: Option<String>,
    },
}

use super::{AppHub, Workspace};
use crate::features::editor::EditorView;

#[derive(Clone, Debug)]
pub enum Destination {
    New,
    Open(PathBuf),
    OpenAt(PathBuf, usize),
    EnterPreview,
    Close,
    ContinueClose,
}

/// 打开时使用规范路径比较，保留原始路径用于显示与写盘。
pub fn document_path_key(path: &Path) -> String {
    let path = fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_owned());
    let value = path.to_string_lossy();
    #[cfg(windows)]
    return value.replace('/', "\\").to_lowercase();
    #[cfg(not(windows))]
    value.into_owned()
}

pub fn first_free_untitled(indices: impl IntoIterator<Item = u32>) -> u32 {
    let used: std::collections::HashSet<_> = indices.into_iter().collect();
    (1..).find(|index| !used.contains(index)).unwrap()
}

/// 单标签草稿后台 I/O 并发闸门：用单调序号淘汰过时任务，并用互斥锁序列化落盘与清理操作。
#[derive(Default)]
struct DraftIoGate {
    latest_seq: AtomicU64,
    last_written_seq: AtomicU64,
    io_lock: Mutex<()>,
}

#[derive(Clone, Default)]
struct DraftDiscard {
    seq: u64,
    recovery_paths: Vec<PathBuf>,
}

impl DraftIoGate {
    fn next_seq(&self) -> u64 {
        self.latest_seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn is_current(&self, seq: u64) -> bool {
        self.latest_seq.load(Ordering::Acquire) == seq
    }

    fn last_written_seq(&self) -> u64 {
        self.last_written_seq.load(Ordering::Acquire)
    }

    fn lock_io(&self) -> MutexGuard<'_, ()> {
        self.io_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// 在后台线程持锁执行草稿写盘或恢复交接；若在等待锁期间已被更新操作取代则跳过并返回 `Ok(false)`。
fn execute_draft_write(
    gate: &DraftIoGate,
    seq: u64,
    store: &Store,
    key: (u64, u64),
    draft: &Draft,
    archive_name: Option<&str>,
    handoff_from: Option<&Path>,
) -> Result<bool> {
    let _io = gate.lock_io();
    if !gate.is_current(seq) {
        return Ok(false);
    }
    match (handoff_from, archive_name) {
        (Some(old_path), Some(archive)) => {
            store.handoff_pending_tab_draft_with_archive(key.0, key.1, old_path, draft, archive)?;
        }
        (None, Some(archive)) => {
            store.save_tab_draft_with_archive(key.0, key.1, draft, archive)?;
        }
        (Some(old_path), None) => {
            store.handoff_pending_tab_draft(key.0, key.1, old_path, draft)?;
        }
        (None, None) => {
            store.save_tab_draft(key.0, key.1, draft)?;
        }
    }
    gate.last_written_seq.store(seq, Ordering::Release);
    Ok(true)
}

/// 持锁执行草稿清理，保留已经成功写入的更新草稿，并清理已放弃的独立恢复来源。
fn execute_draft_discard(
    gate: &DraftIoGate,
    seq: u64,
    store: &Store,
    key: (u64, u64),
    recovery_paths: &[PathBuf],
) -> Result<()> {
    let _io = gate.lock_io();
    // 已排队但尚未成功的新写入不会覆盖磁盘上的旧草稿，旧草稿仍需清理。
    let mut result = if gate.last_written_seq() < seq {
        store.clear_tab_draft(key.0, key.1)
    } else {
        Ok(())
    };
    for path in recovery_paths {
        if !store.is_tab_draft_path(key.0, key.1, path) {
            result = result.and(store.remove_pending_draft(path));
        }
    }
    result
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TabId(pub u64);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaneId {
    #[default]
    Left,
    Right,
}

impl PaneId {
    pub fn other(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

pub struct DocumentTab {
    pub id: TabId,
    pub editor: Entity<EditorView>,
    pub editor_view: AnyView,
    pub doc: TabDocState,
    pub _subscriptions: Vec<Subscription>,
}

impl DocumentTab {
    pub(super) fn finish_auto_save(&mut self, cx: &mut Context<Workspace>) {
        if let Some(commit) = self.doc.finish_auto_save_write() {
            self.editor.update(cx, |ed, cx| {
                commit.apply_save_point(&mut ed.editor.doc);
                cx.notify();
            });
        }
    }

    pub(super) fn ensure_auto_save(&mut self, enabled: bool, cx: &mut Context<Workspace>) {
        if enabled
            && self.doc.auto_save_timer.is_none()
            && self.editor.read(cx).editor.doc.is_dirty()
        {
            self.doc.schedule_auto_save(true, cx);
        }
    }
}

#[derive(Default)]
pub struct PaneState {
    pub tabs: Vec<DocumentTab>,
    pub active_id: TabId,
}

/// 两个分栏按原顺序归并，返回目标栏的激活项。
pub fn merge_pane_tabs<T>(
    left: &mut Vec<T>,
    right: &mut Vec<T>,
    active: [TabId; 2],
    keep: PaneId,
) -> TabId {
    left.append(right);
    match keep {
        PaneId::Left => active[0],
        PaneId::Right => active[1],
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum EmptyPaneAction {
    Keep,
    ClearEmpty,
    Collapse(PaneId),
}

pub fn after_tab_removal(split: bool, left_empty: bool, right_empty: bool) -> EmptyPaneAction {
    match (split, left_empty, right_empty) {
        (true, true, false) => EmptyPaneAction::Collapse(PaneId::Right),
        (true, false, true) => EmptyPaneAction::Collapse(PaneId::Left),
        (_, true, true) => EmptyPaneAction::ClearEmpty,
        _ => EmptyPaneAction::Keep,
    }
}

impl PaneState {
    pub fn active(&self) -> Option<&DocumentTab> {
        self.tabs.iter().find(|tab| tab.id == self.active_id)
    }

    // 删除激活项后优先选择它右侧的邻居。
    pub fn remove(&mut self, index: usize) -> DocumentTab {
        let tab = self.tabs.remove(index);
        if tab.id == self.active_id {
            self.active_id = self
                .tabs
                .get(index)
                .or_else(|| self.tabs.last())
                .map_or(TabId::default(), |tab| tab.id);
        }
        tab
    }
}

#[derive(Clone, Copy)]
pub enum CloseSequence {
    CloseTab(TabId),
    CloseOthers { pane: PaneId, keep: TabId },
    CloseWindow,
}

pub struct WindowSession {
    pub window_id: u64,
    pub store: Option<Store>,
    pub settings: Settings,
    pub modal: bool,
    pub closing: bool,
    pub notice: Option<String>,
}

impl WindowSession {
    pub fn new(window_id: u64, settings: Settings) -> Self {
        Self {
            window_id,
            store: Store::local().ok(),
            settings,
            modal: false,
            closing: false,
            notice: None,
        }
    }

    pub fn markdown_options(&self) -> MarkdownOptions {
        self.settings.markdown.to_core_options()
    }

    pub fn edit_options(&self) -> EditOptions {
        let md = &self.settings.markdown;
        EditOptions {
            auto_pair_brackets: self.settings.editor.auto_pair_brackets,
            auto_pair_markdown: self.settings.editor.auto_pair_markdown,
            inline_math: md.enable_inline_math,
            remap_cjk_punctuation: md.remap_cjk_punctuation,
            indent: self.settings.editor.indent_options(),
            default_line_ending: self.settings.editor.default_line_ending.into(),
            heading_style: md.heading_style.into(),
            ul_style: md.ul_style.into(),
            ol_style: md.ol_style.into(),
            code_indent_size: md.effective_code_indent_size(),
            shift_tab_auto_indent: md.shift_tab_auto_indent,
            default_code_lang_markdown: None,
            default_code_lang_menubar: None,
        }
    }

    /// 只提交本次操作涉及的字段，并同步当前文档窗口使用的设置。
    pub fn update_settings(
        &mut self,
        update: impl FnOnce(&mut Settings),
        cx: &mut Context<Workspace>,
    ) {
        self.settings = AppHub::update_settings(Some(self.window_id), update, cx);
    }

    /// 仅记录窗口尺寸与最大化状态，跳过跨窗口广播，避免拖拽缩放时引发全应用冗余重绘。
    pub fn update_window_bounds_settings(
        &mut self,
        update: impl FnOnce(&mut Settings),
        cx: &mut Context<Workspace>,
    ) {
        self.settings = AppHub::update_window_bounds_settings(update, cx);
    }

    pub fn add_recent(&mut self, path: &Path, cx: &mut Context<Workspace>) {
        if !self.settings.file.remember_recent {
            return;
        }
        self.update_settings(
            |settings| {
                settings.recent.retain(|item| item != path);
                settings.recent.insert(0, path.to_owned());
                settings.recent.truncate(MAX_RECENT_FILES);
                settings.file.last_opened_file = Some(path.to_owned());
            },
            cx,
        );
        AppHub::schedule_save_settings(cx);
    }

    pub fn remove_recent(&mut self, path: &Path, cx: &mut Context<Workspace>) {
        if self.settings.recent.iter().any(|item| item == path) {
            self.update_settings(|settings| settings.recent.retain(|item| item != path), cx);
            AppHub::schedule_save_settings(cx);
        }
    }

    pub fn clear_recent_files_only(&mut self, cx: &mut Context<Workspace>) {
        if self.settings.recent.is_empty() {
            return;
        }
        self.update_settings(|settings| settings.recent.clear(), cx);
        AppHub::schedule_save_settings(cx);
    }
}

pub struct TabDocState {
    window_id: u64,
    pub tab_id: TabId,
    store: Option<Store>,
    pub path: Option<PathBuf>,
    pub opening_path: Option<PathBuf>,
    pub opening_caret: Option<usize>,
    pub untitled_index: u32,
    pub bom: bool,
    pub hash: Option<[u8; 32]>,
    pub conflict: bool,
    pub saving: bool,
    draft_timer: Option<Task<()>>,
    draft_archive_name: Option<String>,
    draft_gate: Arc<DraftIoGate>,
    draft_write_in_flight: bool,
    recovered_draft_path: Option<PathBuf>,
    last_draft_discard_seq: u64,
    pending_draft_discard: Option<DraftDiscard>,
    pub auto_save_timer: Option<Task<()>>,
    auto_save_write: Option<Arc<AutoSaveWrite>>,
    auto_save_queued: bool,
    activation_check: Option<Task<()>>,
    pub open_seq: u64,
    pub open_task: Option<Task<()>>,
}

#[derive(Default)]
enum AutoSaveWriteState {
    #[default]
    Pending,
    Cancelled,
    Finished(Option<AutoSaveCommit>),
}

#[derive(Clone, Copy)]
pub(super) struct AutoSaveCommit {
    pub(super) hash: [u8; 32],
    save_point: Option<DocumentSavePoint>,
}

impl AutoSaveCommit {
    pub(super) fn new(hash: [u8; 32], save_point: Option<DocumentSavePoint>) -> Self {
        Self { hash, save_point }
    }

    pub(super) fn apply_save_point(self, doc: &mut Document) {
        if let Some(point) = self.save_point {
            doc.mark_saved_at(point);
        } else {
            // 图片地址被重写，磁盘正文暂时不对应任何编辑历史状态。
            doc.mark_recovered();
        }
    }
}

/// 手动保存可取消尚未落盘的任务，或取得已经提交的新哈希，无需等待 UI 回调。
#[derive(Default)]
pub(super) struct AutoSaveWrite(Mutex<AutoSaveWriteState>);

impl AutoSaveWrite {
    pub(super) fn run(
        &self,
        save: impl FnOnce() -> Result<(String, AutoSaveCommit)>,
    ) -> Option<Result<(String, AutoSaveCommit)>> {
        let mut state = self.0.lock().unwrap_or_else(|err| err.into_inner());
        if !matches!(*state, AutoSaveWriteState::Pending) {
            return None;
        }
        let result = save();
        *state = AutoSaveWriteState::Finished(result.as_ref().ok().map(|(_, commit)| *commit));
        Some(result)
    }

    fn cancel_or_committed(&self) -> Option<AutoSaveCommit> {
        let mut state = self.0.lock().unwrap_or_else(|err| err.into_inner());
        if let AutoSaveWriteState::Finished(commit) = *state {
            return commit;
        }
        *state = AutoSaveWriteState::Cancelled;
        None
    }
}

/// 供手动保存与后台自动保存共用的快照写盘函数（严格对标 Typora：保存时不改写文档内图片路径）。
pub fn save_snapshot_detached(
    orig_path: Option<&Path>,
    orig_hash: Option<[u8; 32]>,
    bom: bool,
    current_text: &str,
    target: &Path,
) -> Result<[u8; 32]> {
    let expected = if orig_path
        .is_some_and(|path| document_path_key(path) == document_path_key(target))
    {
        orig_hash
    } else {
        disk_hash(target)?
    };
    write_document(target, current_text, bom, expected)
}

impl TabDocState {
    pub fn new(window_id: u64, tab_id: TabId, store: Option<Store>, untitled_index: u32) -> Self {
        Self {
            window_id,
            tab_id,
            store,
            untitled_index,
            path: None,
            opening_path: None,
            opening_caret: None,
            bom: false,
            hash: None,
            conflict: false,
            saving: false,
            draft_timer: None,
            draft_archive_name: None,
            draft_gate: Arc::default(),
            draft_write_in_flight: false,
            recovered_draft_path: None,
            last_draft_discard_seq: 0,
            pending_draft_discard: None,
            auto_save_timer: None,
            auto_save_write: None,
            auto_save_queued: false,
            activation_check: None,
            open_seq: 0,
            open_task: None,
        }
    }

    pub fn display_name(&self) -> String {
        self.path
            .as_ref()
            .or(self.opening_path.as_ref())
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| match self.untitled_index {
                0 | 1 => "未命名".into(),
                index => format!("未命名-{index}"),
            })
    }

    pub fn tooltip_text(&self) -> String {
        self.path
            .as_ref()
            .or(self.opening_path.as_ref())
            .map_or_else(
                || self.display_name(),
                |path| path.to_string_lossy().into_owned(),
            )
    }

    /// 只有出现新的清理范围时才推进序号，重复清理继续等待原任务。
    fn prepare_draft_discard(&mut self) -> Option<DraftDiscard> {
        self.draft_timer.take();
        self.auto_save_timer.take();
        self.draft_archive_name = None;
        // 后台成功写入的序号可直接读到，关窗无需等待写入完成回调更新状态。
        let has_new_draft = self.draft_gate.last_written_seq() > self.last_draft_discard_seq;
        if !has_new_draft && !self.draft_write_in_flight && self.recovered_draft_path.is_none() {
            return None;
        }
        self.draft_write_in_flight = false;
        let mut discard = self.pending_draft_discard.take().unwrap_or_default();
        discard.seq = self.draft_gate.next_seq();
        self.last_draft_discard_seq = discard.seq;
        discard
            .recovery_paths
            .extend(self.recovered_draft_path.take());
        self.pending_draft_discard = Some(discard.clone());
        Some(discard)
    }

    pub fn discard_draft(&mut self, cx: &mut Context<Workspace>) {
        let Some(discard) = self.prepare_draft_discard() else {
            return;
        };
        let Some(store) = self.store.clone() else {
            return;
        };
        let tab_id = self.tab_id;
        let key = (self.window_id, tab_id.0);
        let gate = self.draft_gate.clone();
        let seq = discard.seq;
        cx.spawn(async move |weak, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    execute_draft_discard(&gate, seq, &store, key, &discard.recovery_paths)
                })
                .await;
            _ = weak.update(cx, |this, cx| {
                let Some(tab) = this.tab_by_id_mut(tab_id) else {
                    return;
                };
                let pending_seq = tab
                    .doc
                    .pending_draft_discard
                    .as_ref()
                    .map(|pending| pending.seq);
                if pending_seq != Some(seq) {
                    return;
                }
                match result {
                    Ok(()) => tab.doc.pending_draft_discard = None,
                    Err(error) => this.note(format!("无法清理恢复草稿：{error:#}"), cx),
                }
            });
        })
        .detach();
    }

    /// 关窗前接手待清理的草稿，等待在途写入结束并删除已保存或已放弃的记录。
    pub fn discard_draft_sync(&mut self) {
        self.finish_auto_save_write();
        self.prepare_draft_discard();
        if let (Some(discard), Some(store)) = (&self.pending_draft_discard, &self.store)
            && execute_draft_discard(
                &self.draft_gate,
                discard.seq,
                store,
                (self.window_id, self.tab_id.0),
                &discard.recovery_paths,
            )
            .is_ok()
        {
            self.pending_draft_discard = None;
        }
    }

    /// 恢复草稿被用户接受后立即在后台交接至当前窗口草稿（先写新、再删旧，写盘失败时保留旧记录）。
    pub fn handoff_recovered_draft(
        &mut self,
        old_path: PathBuf,
        draft: Draft,
        cx: &mut Context<Workspace>,
    ) {
        self.draft_timer.take();
        self.recovered_draft_path = Some(old_path.clone());
        self.spawn_draft_write(draft, None, Some(old_path), cx);
    }

    fn spawn_draft_write_snapshot(
        &mut self,
        mut draft: Draft,
        snapshot: pumice_core::Rope,
        archive_name: Option<String>,
        handoff_from: Option<PathBuf>,
        cx: &mut Context<Workspace>,
    ) {
        let Some(store) = self.store.clone() else {
            return;
        };
        let tab_id = self.tab_id;
        let key = (self.window_id, tab_id.0);
        let gate = self.draft_gate.clone();
        let seq = gate.next_seq();
        self.draft_write_in_flight = true;

        cx.spawn(async move |weak, cx| {
            let bg_gate = gate.clone();
            let bg_handoff = handoff_from.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    if !bg_gate.is_current(seq) {
                        return Ok(false);
                    }
                    draft.source = snapshot.to_string();
                    execute_draft_write(
                        &bg_gate,
                        seq,
                        &store,
                        key,
                        &draft,
                        archive_name.as_deref(),
                        bg_handoff.as_deref(),
                    )
                })
                .await;
            _ = weak.update(cx, |this, cx| {
                let Some(tab) = this.tab_by_id_mut(tab_id) else {
                    return;
                };
                match result {
                    Ok(true) => {
                        if let Some(old) = handoff_from
                            && tab.doc.recovered_draft_path.as_ref() == Some(&old)
                        {
                            tab.doc.recovered_draft_path = None;
                        }
                        if tab.doc.draft_gate.is_current(seq) {
                            tab.doc.draft_write_in_flight = false;
                        }
                    }
                    Ok(false) => {}
                    Err(error) => {
                        if tab.doc.draft_gate.is_current(seq) {
                            tab.doc.draft_write_in_flight = false;
                            this.note(format!("无法保存恢复草稿：{error:#}"), cx);
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn spawn_draft_write(
        &mut self,
        draft: Draft,
        archive_name: Option<String>,
        handoff_from: Option<PathBuf>,
        cx: &mut Context<Workspace>,
    ) {
        let Some(store) = self.store.clone() else {
            return;
        };
        let tab_id = self.tab_id;
        let key = (self.window_id, tab_id.0);
        let gate = self.draft_gate.clone();
        let seq = gate.next_seq();
        self.draft_write_in_flight = true;

        cx.spawn(async move |weak, cx| {
            let bg_gate = gate.clone();
            let bg_handoff = handoff_from.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    execute_draft_write(
                        &bg_gate,
                        seq,
                        &store,
                        key,
                        &draft,
                        archive_name.as_deref(),
                        bg_handoff.as_deref(),
                    )
                })
                .await;
            _ = weak.update(cx, |this, cx| {
                let Some(tab) = this.tab_by_id_mut(tab_id) else {
                    return;
                };
                match result {
                    Ok(true) => {
                        if let Some(old) = handoff_from
                            && tab.doc.recovered_draft_path.as_ref() == Some(&old)
                        {
                            tab.doc.recovered_draft_path = None;
                        }
                        if tab.doc.draft_gate.is_current(seq) {
                            tab.doc.draft_write_in_flight = false;
                        }
                    }
                    Ok(false) => {}
                    Err(error) => {
                        if tab.doc.draft_gate.is_current(seq) {
                            tab.doc.draft_write_in_flight = false;
                            this.note(format!("无法保存恢复草稿：{error:#}"), cx);
                        }
                    }
                }
            });
        })
        .detach();
    }

    pub fn schedule_draft(&mut self, cx: &mut Context<Workspace>) {
        if self.store.is_none() {
            return;
        }
        let tab_id = self.tab_id;
        self.draft_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(650))
                .await;
            _ = weak.update(cx, |this, cx| {
                let default_ext = this.session.settings.file.effective_extension().to_owned();
                let Some(tab) = this.tab_by_id_mut(tab_id) else {
                    return;
                };
                let ed = &tab.editor.read(cx).editor;
                if !ed.doc.is_dirty() {
                    tab.doc.discard_draft(cx);
                    return;
                }
                // UI 线程仅 O(1) 克隆 Rope 快照，将 `to_string()` 与落盘全部移至后台线程。
                let snapshot = ed.doc.snapshot();
                let draft_meta = Draft {
                    path: tab.doc.path.clone(),
                    bom: tab.doc.bom,
                    disk_hash: tab.doc.hash,
                    source: String::new(),
                    content_file: None,
                    caret: ed.selection.head,
                };
                let archive_name = tab
                    .doc
                    .draft_archive_name
                    .get_or_insert_with(|| {
                        let stem = draft_meta
                            .path
                            .as_deref()
                            .and_then(Path::file_stem)
                            .and_then(|v| v.to_str())
                            .unwrap_or("未命名");
                        let ext = draft_meta
                            .path
                            .as_deref()
                            .and_then(Path::extension)
                            .and_then(|v| v.to_str())
                            .unwrap_or(&default_ext);
                        Store::format_draft_archive_name(stem, ext)
                    })
                    .clone();
                let handoff_from = tab.doc.recovered_draft_path.clone();
                tab.doc.spawn_draft_write_snapshot(
                    draft_meta,
                    snapshot,
                    Some(archive_name),
                    handoff_from,
                    cx,
                );
            });
        }));
    }

    /// 对绑定文件按标签独立防抖，保存时仍校验磁盘哈希。
    pub fn schedule_auto_save(&mut self, enabled: bool, cx: &mut Context<Workspace>) {
        self.auto_save_timer.take();
        if !enabled || self.conflict {
            return;
        }
        let Some(target) = self.path.clone() else {
            return;
        };
        let tab_id = self.tab_id;
        self.auto_save_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1500))
                .await;
            _ = weak.update(cx, |this, cx| {
                if !this.session.settings.file.auto_save {
                    return;
                }
                let modal = this.session.modal;
                let Some(tab) = this.tab_by_id_mut(tab_id) else {
                    return;
                };
                tab.doc.auto_save_timer.take();
                if tab.doc.path.as_ref() == Some(&target)
                    && !tab.doc.conflict
                    && tab.editor.read(cx).editor.doc.is_dirty()
                {
                    if modal {
                        tab.doc.schedule_auto_save(true, cx);
                    } else {
                        this.silent_auto_save_to(tab_id, target, cx);
                    }
                }
            });
        }));
    }

    pub(super) fn begin_auto_save(&mut self) -> Option<Arc<AutoSaveWrite>> {
        self.auto_save_timer.take();
        if self.auto_save_write.is_some() {
            // 已在写盘，完成后再读取最新的文档和磁盘基准。
            self.auto_save_queued = true;
            return None;
        }
        self.activation_check.take();
        let write = Arc::new(AutoSaveWrite::default());
        self.auto_save_write = Some(write.clone());
        Some(write)
    }

    /// 仅当前后台任务可以回填，返回是否还有已到期的保存请求。
    pub(super) fn complete_auto_save(&mut self, write: &Arc<AutoSaveWrite>) -> Option<bool> {
        if !self
            .auto_save_write
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, write))
        {
            return None;
        }
        self.auto_save_write.take();
        Some(std::mem::take(&mut self.auto_save_queued))
    }

    /// 手动保存或更换文档前接管后台任务的磁盘状态。
    fn finish_auto_save_write(&mut self) -> Option<AutoSaveCommit> {
        self.activation_check.take();
        self.auto_save_queued = false;
        let commit = self.auto_save_write.take()?.cancel_or_committed()?;
        self.hash = Some(commit.hash);
        self.conflict = false;
        Some(commit)
    }

    pub fn check_disk(&mut self, generation: u64, revision: u64, cx: &mut Context<Workspace>) {
        if self.auto_save_write.is_some() {
            return;
        }
        let Some(path) = self.path.clone() else {
            return;
        };
        let expected = self.hash;
        let tab_id = self.tab_id;
        self.activation_check = Some(cx.spawn(async move |weak, cx| {
            let check = path.clone();
            let hash = cx
                .background_executor()
                .spawn(async move { disk_hash(&check) })
                .await;
            _ = weak.update(cx, |this, cx| {
                let Some(tab) = this.tab_by_id_mut(tab_id) else {
                    return;
                };
                let ed = &tab.editor.read(cx).editor;
                if ed.generation == generation
                    && ed.doc.revision() == revision
                    && tab.doc.path.as_ref() == Some(&path)
                    && tab.doc.hash == expected
                    && let Ok(hash) = hash
                {
                    tab.doc.conflict = hash != expected;
                    cx.notify();
                }
            });
        }));
    }

    pub fn draft_assets_dir(&self) -> Option<PathBuf> {
        self.store.as_ref().map(Store::draft_assets_dir)
    }

    pub fn save_snapshot(&self, current_text: &str, target: &Path) -> Result<[u8; 32]> {
        save_snapshot_detached(
            self.path.as_deref(),
            self.hash,
            self.bom,
            current_text,
            target,
        )
    }

    /// 规划本地图片（文件对话框或拖拽）的插入行为，对齐 Typora 1.14.18：
    /// - 不命中复制规则、未保存且非固定绝对目录、或原图已在目标目录内 → 直接引用原路径；
    /// - 目标目录已存在 → 立即复制；
    /// - 目标目录不存在 → 返回 `NeedsCreateDir` 交由确认弹窗处理。
    pub fn plan_local_picture_insert(
        &self,
        images: &ImageSettings,
        source: &str,
        path: &Path,
    ) -> Result<LocalImagePlan> {
        let yaml = extract_front_matter_yaml(source);
        let alt = image_alt_from_name(path);
        let (target_dir_opt, warning) =
            images.resolve_insert_target_dir(source, self.path.as_deref(), false);
        let Some(target_info) = target_dir_opt else {
            let target = format_image_reference_with_yaml(self.path.as_deref(), yaml, path, images)?;
            return Ok(LocalImagePlan::DirectReference {
                target,
                alt,
                warning,
            });
        };
        if is_path_directly_in_dir(path, &target_info.dir) {
            let target = format_image_reference_with_yaml(self.path.as_deref(), yaml, path, images)?;
            return Ok(LocalImagePlan::DirectReference {
                target,
                alt,
                warning,
            });
        }
        if target_info.exists {
            return Ok(LocalImagePlan::CopyNow {
                target_dir: target_info.dir,
                alt,
                warning,
            });
        }
        let fallback_target =
            format_image_reference_with_yaml(self.path.as_deref(), yaml, path, images)?;
        Ok(LocalImagePlan::NeedsCreateDir {
            target_dir: target_info.dir,
            fallback_target,
            alt,
            warning,
        })
    }

    /// 将剪贴板位图/虚拟文件/`blob:` 字节写入真实目录（保留 PNG/GIF/JPG/WebP/SVG 原格式，
    /// 已保存文档写入配置目录，未保存且无固定绝对目录时写入 `draft-assets`）。
    pub fn save_binary_image_bytes(
        &self,
        images: &ImageSettings,
        source: &str,
        preferred_name: Option<&str>,
        extension: &str,
        bytes: &[u8],
    ) -> Result<InsertedPicture> {
        let clean_ext = extension.trim().trim_start_matches('.').to_ascii_lowercase();
        let preserve_raw = matches!(
            clean_ext.as_str(),
            "png" | "gif" | "jpg" | "jpeg" | "webp" | "svg"
        );
        let (final_bytes, final_ext) = if preserve_raw {
            let norm_ext = if clean_ext == "jpeg" {
                "jpg"
            } else {
                clean_ext.as_str()
            };
            (bytes.to_vec(), norm_ext.to_owned())
        } else {
            let decoded = image::load_from_memory(bytes)?;
            let mut encoded = std::io::Cursor::new(Vec::new());
            decoded.write_to(&mut encoded, image::ImageFormat::Png)?;
            (encoded.into_inner(), "png".to_owned())
        };

        let file_name = preferred_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|name| {
                if Path::new(name).extension().is_some() {
                    name.to_owned()
                } else {
                    format!("{name}.{final_ext}")
                }
            })
            .unwrap_or_else(|| clipboard_image_filename_with_ext(&final_ext));

        let alt = image_alt_from_name(Path::new(&file_name));
        let (target_dir_opt, warning) =
            images.resolve_insert_target_dir(source, self.path.as_deref(), true);
        let dest_dir = match target_dir_opt {
            Some(info) => info.dir,
            None => self
                .draft_assets_dir()
                .context("本地图片暂存目录不可用")?,
        };
        let (_, target) = save_bytes_image_typora(
            &final_bytes,
            &file_name,
            &dest_dir,
            self.path.as_deref(),
            source,
            images,
        )?;
        Ok(InsertedPicture {
            target,
            alt,
            warning,
        })
    }

    /// 按 Typora 规则将本地图片立即复制到已存在的目标目录并返回格式化引用路径。
    pub fn copy_local_picture_now(
        &self,
        images: &ImageSettings,
        source: &str,
        src: &Path,
        target_dir: &Path,
    ) -> Result<String> {
        let (_, target) =
            copy_image_typora(src, target_dir, self.path.as_deref(), source, images)?;
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    #[test]
    fn files_reuse_the_lowest_available_untitled_index() {
        assert_eq!(first_free_untitled([]), 1);
        assert_eq!(first_free_untitled([3, 1, 3]), 2);
        assert_eq!(first_free_untitled([2, 3]), 1);
        let mut tab = TabDocState::new(1, TabId(1), None, 2);
        assert_eq!(tab.display_name(), "未命名-2");
        tab.path = Some(PathBuf::from("notes/中文.md"));
        assert_eq!(tab.display_name(), "中文.md");
        assert_eq!(tab.tooltip_text(), "notes/中文.md");
    }

    #[test]
    fn files_collapse_only_the_empty_side_and_clear_when_all_tabs_closed() {
        use EmptyPaneAction::*;
        assert_eq!(after_tab_removal(false, true, true), ClearEmpty);
        assert_eq!(after_tab_removal(false, false, true), Keep);
        assert_eq!(
            after_tab_removal(true, true, false),
            Collapse(PaneId::Right)
        );
        assert_eq!(after_tab_removal(true, false, true), Collapse(PaneId::Left));
        assert_eq!(after_tab_removal(true, false, false), Keep);
    }

    #[test]
    fn files_merge_both_sides_without_losing_the_target_active_tab() {
        for (keep, selected) in [(PaneId::Left, TabId(2)), (PaneId::Right, TabId(4))] {
            let mut left = vec![TabId(1), TabId(2)];
            let mut right = vec![TabId(3), TabId(4)];
            let active = merge_pane_tabs(&mut left, &mut right, [TabId(2), TabId(4)], keep);
            assert_eq!(active, selected);
            assert_eq!(left, [TabId(1), TabId(2), TabId(3), TabId(4)]);
            assert!(right.is_empty());
        }
    }

    fn temp_store(label: &str) -> (PathBuf, Store) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "pumice-draft-gate-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        (root.clone(), Store::from_root(root))
    }

    fn sample_draft(source: &str) -> Draft {
        Draft {
            path: None,
            bom: false,
            disk_hash: None,
            source: source.into(),
            content_file: None,
            caret: 0,
        }
    }

    #[test]
    fn manual_save_supersedes_an_auto_save_that_has_not_started() {
        let mut tab = TabDocState::new(1, TabId(1), None, 1);
        let queued = tab.begin_auto_save().unwrap();

        tab.finish_auto_save_write();

        assert!(queued.run(|| panic!("手动保存已取消这次写入")).is_none());
        assert_eq!(tab.complete_auto_save(&queued), None);
    }

    #[test]
    fn manual_save_adopts_the_committed_hash_before_the_auto_save_callback() {
        let (root, _) = temp_store("manual-after-auto");
        let target = root.join("document.md");
        let mut tab = TabDocState::new(1, TabId(1), None, 1);
        tab.path = Some(target.clone());
        tab.hash = Some(write_document(&target, "原文", false, None).unwrap());
        let write = tab.begin_auto_save().unwrap();
        let (_, commit) = write
            .run(|| {
                let hash = tab.save_snapshot("自动保存", &target)?;
                Ok(("自动保存".to_owned(), AutoSaveCommit::new(hash, None)))
            })
            .unwrap()
            .unwrap();

        tab.finish_auto_save_write();

        assert_eq!(tab.hash, Some(commit.hash));
        assert_eq!(tab.complete_auto_save(&write), None);
        assert!(tab.save_snapshot("手动保存", &target).is_ok());
        assert_eq!(fs::read_to_string(&target).unwrap(), "手动保存");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn auto_save_coalesces_a_request_that_arrives_during_a_write() {
        let mut tab = TabDocState::new(1, TabId(1), None, 1);
        let first = tab.begin_auto_save().unwrap();
        assert!(tab.begin_auto_save().is_none());

        assert_eq!(tab.complete_auto_save(&first), Some(true));
        assert!(tab.begin_auto_save().is_some());
        assert_eq!(tab.complete_auto_save(&first), None);
    }

    #[test]
    fn stale_write_after_discard_is_skipped_and_does_not_resurrect_draft() {
        let (root, store) = temp_store("stale-write");
        let gate = DraftIoGate::default();

        let write_seq = gate.next_seq();
        let discard_seq = gate.next_seq();

        execute_draft_discard(&gate, discard_seq, &store, (1, 1), &[]).unwrap();
        let written = execute_draft_write(
            &gate,
            write_seq,
            &store,
            (1, 1),
            &sample_draft("stale-content"),
            None,
            None,
        )
        .unwrap();

        assert!(!written);
        assert!(store.list_pending_drafts().unwrap().is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn write_then_discard_leaves_no_draft_or_legacy_handoff_source() {
        let (root, store) = temp_store("write-then-discard");
        let gate = DraftIoGate::default();
        let legacy = sample_draft("legacy-body");
        store.save_draft(&legacy).unwrap();
        let legacy_path = root.join("draft.json");

        let write_seq = gate.next_seq();
        assert!(
            execute_draft_write(
                &gate,
                write_seq,
                &store,
                (1, 1),
                &sample_draft("edited"),
                None,
                Some(&legacy_path),
            )
            .unwrap()
        );
        assert!(!legacy_path.exists());
        assert_eq!(store.list_pending_drafts().unwrap().len(), 1);

        let discard_seq = gate.next_seq();
        execute_draft_discard(&gate, discard_seq, &store, (1, 1), &[]).unwrap();
        assert!(store.list_pending_drafts().unwrap().is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn superseded_discard_preserves_newer_window_draft_but_cleans_extra_legacy_path() {
        let (root, store) = temp_store("superseded-discard");
        let gate = DraftIoGate::default();
        store.save_draft(&sample_draft("old-legacy")).unwrap();
        let legacy_path = root.join("draft.json");

        let discard_seq = gate.next_seq();
        let newer_write_seq = gate.next_seq();

        assert!(
            execute_draft_write(
                &gate,
                newer_write_seq,
                &store,
                (1, 1),
                &sample_draft("fresh-doc"),
                None,
                None,
            )
            .unwrap()
        );
        // 晚到的旧清理任务不得删除更新的 session-1-1.json，但仍应清理已逻辑放弃的旧 legacy 路径。
        execute_draft_discard(
            &gate,
            discard_seq,
            &store,
            (1, 1),
            std::slice::from_ref(&legacy_path),
        )
        .unwrap();

        assert!(!legacy_path.exists());
        let pending = store.list_pending_drafts().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].1.source, "fresh-doc");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn save_then_new_keeps_the_first_discard_pending() {
        let (root, store) = temp_store("save-then-new");
        let mut session = TabDocState::new(1, TabId(1), None, 1);
        session.store = Some(store.clone());
        let write_seq = session.draft_gate.next_seq();
        assert!(
            execute_draft_write(
                &session.draft_gate,
                write_seq,
                &store,
                (1, 1),
                &sample_draft("saved-doc"),
                None,
                None,
            )
            .unwrap()
        );

        // 保存先排队清理，新建文档再次请求清理时复用原任务。
        let discard = session.prepare_draft_discard().unwrap();
        assert!(session.prepare_draft_discard().is_none());
        assert!(session.draft_gate.is_current(discard.seq));
        execute_draft_discard(
            &session.draft_gate,
            discard.seq,
            &store,
            (1, 1),
            &discard.recovery_paths,
        )
        .unwrap();

        assert!(store.list_pending_drafts().unwrap().is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn close_takes_over_cleanup_already_queued_by_save() {
        let (root, store) = temp_store("save-then-close");
        store
            .save_tab_draft(1, 1, &sample_draft("saved-doc"))
            .unwrap();
        store
            .save_window_draft(2, &sample_draft("other-window"))
            .unwrap();
        store.save_draft(&sample_draft("recovered-source")).unwrap();
        let mut session = TabDocState::new(1, TabId(1), None, 1);
        session.store = Some(store.clone());
        session.recovered_draft_path = Some(root.join("draft.json"));

        // 模拟关窗先于后台任务执行，关窗必须接手本窗口草稿和原恢复记录。
        session.prepare_draft_discard().unwrap();
        session.discard_draft_sync();

        assert!(session.pending_draft_discard.is_none());
        let pending = store.list_pending_drafts().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].1.source, "other-window");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn queued_new_write_does_not_keep_old_draft_on_disk() {
        let (root, store) = temp_store("discard-before-new-write");
        store
            .save_tab_draft(1, 1, &sample_draft("saved-doc"))
            .unwrap();
        let gate = DraftIoGate::default();
        let discard_seq = gate.next_seq();
        let new_write_seq = gate.next_seq();

        execute_draft_discard(&gate, discard_seq, &store, (1, 1), &[]).unwrap();
        assert!(store.list_pending_drafts().unwrap().is_empty());
        assert!(
            execute_draft_write(
                &gate,
                new_write_seq,
                &store,
                (1, 1),
                &sample_draft("fresh-doc"),
                None,
                None,
            )
            .unwrap()
        );
        assert_eq!(
            store.list_pending_drafts().unwrap()[0].1.source,
            "fresh-doc"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn closing_untouched_window_preserves_unclaimed_recovery_draft() {
        let (root, store) = temp_store("unclaimed-draft");
        store
            .save_window_draft(1, &sample_draft("previous-run"))
            .unwrap();
        let mut session = TabDocState::new(1, TabId(1), None, 1);
        session.store = Some(store.clone());

        session.discard_draft_sync();

        assert_eq!(
            store.list_pending_drafts().unwrap()[0].1.source,
            "previous-run"
        );
        let _ = fs::remove_dir_all(root);
    }
}
