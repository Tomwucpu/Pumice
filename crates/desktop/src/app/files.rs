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
use gpui::{Context, Task};
use pumice_core::{EditOptions, MarkdownOptions};
use pumice_storage::{
    Draft, MAX_RECENT_FILES, PendingPicture, Settings, Store, disk_hash, format_image_reference,
    prepare_pictures, stage, write_document,
};

/// 单次图片插入预处理结果。
pub struct PreparedPicture {
    pub target: String,
    pub is_pending: bool,
    pub warning: Option<String>,
}

use super::{AppHub, Workspace};

#[derive(Clone, Debug)]
pub enum Destination {
    New,
    Open(PathBuf),
    OpenAt(PathBuf, usize),
    EnterPreview,
    Close,
}

/// 单窗口草稿后台 I/O 并发闸门：用单调序号淘汰过时任务，并用互斥锁序列化落盘与清理操作。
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
    window_id: u64,
    draft: &Draft,
    archive_name: Option<&str>,
    handoff_from: Option<&Path>,
) -> Result<bool> {
    let _io = gate.lock_io();
    if !gate.is_current(seq) {
        return Ok(false);
    }
    if let Some(old_path) = handoff_from {
        store.handoff_pending_draft(window_id, old_path, draft)?;
    } else {
        store.save_window_draft(window_id, draft)?;
    }
    gate.last_written_seq.store(seq, Ordering::Release);
    if let Some(archive) = archive_name {
        let _ = store.write_draft_archive(archive, &draft.source, draft.bom);
    }
    Ok(true)
}

/// 持锁执行草稿清理，保留已经成功写入的更新草稿，并清理已放弃的独立恢复来源。
fn execute_draft_discard(
    gate: &DraftIoGate,
    seq: u64,
    store: &Store,
    window_id: u64,
    recovery_paths: &[PathBuf],
) -> Result<()> {
    let _io = gate.lock_io();
    // 已排队但尚未成功的新写入不会覆盖磁盘上的旧草稿，旧草稿仍需清理。
    let mut result = if gate.last_written_seq() < seq {
        store.clear_window_draft(window_id)
    } else {
        Ok(())
    };
    for path in recovery_paths {
        if !store.is_window_draft_path(window_id, path) {
            result = result.and(store.remove_pending_draft(path));
        }
    }
    result
}

pub struct DocumentSession {
    pub window_id: u64,
    pub store: Option<Store>,
    pub settings: Settings,
    pub path: Option<PathBuf>,
    pub bom: bool,
    pub hash: Option<[u8; 32]>,
    pub pending: Vec<PendingPicture>,
    pub conflict: bool,
    pub modal: bool,
    pub closing: bool,
    pub saving: bool,
    pub notice: Option<String>,
    pub draft_timer: Option<Task<()>>,
    pub draft_archive_name: Option<String>,
    draft_gate: Arc<DraftIoGate>,
    draft_write_in_flight: bool,
    recovered_draft_path: Option<PathBuf>,
    last_draft_discard_seq: u64,
    pending_draft_discard: Option<DraftDiscard>,
    pub auto_save_timer: Option<Task<()>>,
    pub activation_check: Option<Task<()>>,
    pub open_seq: u64,
    pub open_task: Option<Task<()>>,
}

impl DocumentSession {
    pub fn new(window_id: u64, settings: Settings) -> Self {
        Self {
            window_id,
            store: Store::local().ok(),
            settings,
            path: None,
            bom: false,
            hash: None,
            pending: Vec::new(),
            conflict: false,
            modal: false,
            closing: false,
            saving: false,
            notice: None,
            draft_timer: None,
            draft_archive_name: None,
            draft_gate: Arc::default(),
            draft_write_in_flight: false,
            recovered_draft_path: None,
            last_draft_discard_seq: 0,
            pending_draft_discard: None,
            auto_save_timer: None,
            activation_check: None,
            open_seq: 0,
            open_task: None,
        }
    }

    pub fn display_name(&self) -> String {
        self.path
            .as_deref()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "未命名".into())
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
            strict_mode: md.strict_mode,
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
        let window_id = self.window_id;
        let gate = self.draft_gate.clone();
        let seq = discard.seq;
        cx.spawn(async move |weak, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    execute_draft_discard(&gate, seq, &store, window_id, &discard.recovery_paths)
                })
                .await;
            _ = weak.update(cx, |this, cx| {
                let pending_seq = this
                    .session
                    .pending_draft_discard
                    .as_ref()
                    .map(|pending| pending.seq);
                if pending_seq != Some(seq) {
                    return;
                }
                match result {
                    Ok(()) => this.session.pending_draft_discard = None,
                    Err(error) => this.note(format!("无法清理恢复草稿：{error:#}"), cx),
                }
            });
        })
        .detach();
    }

    /// 关窗前接手待清理的草稿，等待在途写入结束并删除已保存或已放弃的记录。
    pub fn discard_draft_sync(&mut self) {
        self.prepare_draft_discard();
        if let (Some(discard), Some(store)) = (&self.pending_draft_discard, &self.store)
            && execute_draft_discard(
                &self.draft_gate,
                discard.seq,
                store,
                self.window_id,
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
        let window_id = self.window_id;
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
                        window_id,
                        &draft,
                        archive_name.as_deref(),
                        bg_handoff.as_deref(),
                    )
                })
                .await;
            _ = weak.update(cx, |this, cx| match result {
                Ok(true) => {
                    if let Some(old) = handoff_from
                        && this.session.recovered_draft_path.as_ref() == Some(&old)
                    {
                        this.session.recovered_draft_path = None;
                    }
                    if this.session.draft_gate.is_current(seq) {
                        this.session.draft_write_in_flight = false;
                    }
                }
                Ok(false) => {}
                Err(error) => {
                    if this.session.draft_gate.is_current(seq) {
                        this.session.draft_write_in_flight = false;
                        this.note(format!("无法保存恢复草稿：{error:#}"), cx);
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
        self.draft_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(650))
                .await;
            _ = weak.update(cx, |this, cx| {
                let (dirty, source, caret) = {
                    let ed = &this.editor.read(cx).editor;
                    (
                        ed.doc.is_dirty(),
                        ed.doc.snapshot().to_string(),
                        ed.selection.head,
                    )
                };
                if !dirty {
                    this.session.discard_draft(cx);
                    return;
                }
                let archive_name = this
                    .session
                    .draft_archive_name
                    .get_or_insert_with(|| {
                        let stem = this
                            .session
                            .path
                            .as_deref()
                            .and_then(Path::file_stem)
                            .and_then(|s| s.to_str())
                            .unwrap_or("未命名");
                        let ext = this
                            .session
                            .path
                            .as_deref()
                            .and_then(Path::extension)
                            .and_then(|s| s.to_str())
                            .unwrap_or_else(|| this.session.settings.file.effective_extension());
                        Store::format_draft_archive_name(stem, ext)
                    })
                    .clone();
                let draft = Draft {
                    path: this.session.path.clone(),
                    bom: this.session.bom,
                    disk_hash: this.session.hash,
                    source,
                    pictures: this.session.pending.clone(),
                    caret,
                };
                let handoff_from = this.session.recovered_draft_path.clone();
                this.session
                    .spawn_draft_write(draft, Some(archive_name), handoff_from, cx);
            });
        }));
    }

    /// 开启「自动保存」时，对已绑定路径且无外部冲突的文档执行 1.5 秒防抖静默写盘（绝不覆盖外部修改）。
    pub fn schedule_auto_save(&mut self, cx: &mut Context<Workspace>) {
        self.auto_save_timer.take();
        if !self.settings.file.auto_save || self.conflict {
            return;
        }
        let Some(target) = self.path.clone() else {
            return;
        };
        let expected = self.hash;
        self.auto_save_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1500))
                .await;
            let check_path = target.clone();
            let current_disk_hash = cx
                .background_executor()
                .spawn(async move { disk_hash(&check_path) })
                .await;
            _ = weak.update(cx, |this, cx| {
                this.session.auto_save_timer = None;
                if !this.session.settings.file.auto_save
                    || this.session.modal
                    || this.session.conflict
                    || this.session.path.as_ref() != Some(&target)
                    || this.session.hash != expected
                {
                    return;
                }
                if !this.editor.read(cx).editor.doc.is_dirty() {
                    return;
                }
                match current_disk_hash {
                    Ok(disk) if disk != expected => {
                        this.session.conflict = true;
                        this.note(
                            "检测到磁盘文件已被外部修改，自动保存已暂停；请重新加载或另存为。",
                            cx,
                        );
                        cx.notify();
                    }
                    Ok(_) => {
                        this.silent_auto_save_to(target, cx);
                    }
                    Err(err) => {
                        this.note(format!("自动保存前检查磁盘失败：{err:#}"), cx);
                    }
                }
            });
        }));
    }

    pub fn check_disk(&mut self, cx: &mut Context<Workspace>) {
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
                if this.session.path.as_ref() == Some(&path)
                    && this.session.hash == expected
                    && let Ok(hash) = hash
                {
                    this.session.conflict = hash != expected;
                    cx.notify();
                }
            });
        }));
    }

    pub fn save_snapshot(
        &self,
        current_text: &str,
        target: &Path,
    ) -> Result<(String, [u8; 32])> {
        let expected = if self.path.as_deref() == Some(target) {
            self.hash
        } else {
            disk_hash(target)?
        };
        if disk_hash(target)? != expected {
            anyhow::bail!("磁盘文件已更改。请重新载入或另存为。");
        }
        let prepared = prepare_pictures(
            current_text,
            self.path.as_deref(),
            target,
            &self.pending,
            &self.settings.images,
        )?;
        let hash = write_document(target, &prepared, self.bom, expected)?;
        Ok((prepared, hash))
    }

    pub fn prepare_picture_insert(
        &mut self,
        source: &str,
        path: Option<PathBuf>,
        bytes: Option<Vec<u8>>,
    ) -> Result<PreparedPicture> {
        let (directory, warning) = self.settings.images.directory_for(source, path.is_none());
        let (target, is_pending) = match directory {
            None => {
                let target = format_image_reference(
                    self.path.as_deref(),
                    path.as_deref().context("缺少原图路径")?,
                    &self.settings.images,
                )?;
                (target, false)
            }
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
                let target = self.stage_image_bytes(&image, extension, directory)?;
                (target, true)
            }
        };
        Ok(PreparedPicture {
            target,
            is_pending,
            warning,
        })
    }

    /// 暂存图片字节（供剪贴板、本地文件与网络图片下载复用）并返回 pending 目标标识。
    pub fn stage_image_bytes(
        &mut self,
        bytes: &[u8],
        extension: &str,
        directory: String,
    ) -> Result<String> {
        let picture = stage(
            self.store.as_ref().context("本地图片暂存目录不可用")?,
            bytes,
            extension,
            directory,
        )?;
        let target = picture.target();
        if !self.pending.iter().any(|item| item.target() == target) {
            self.pending.push(picture);
        }
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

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
            pictures: Vec::new(),
            caret: 0,
        }
    }

    #[test]
    fn stale_write_after_discard_is_skipped_and_does_not_resurrect_draft() {
        let (root, store) = temp_store("stale-write");
        let gate = DraftIoGate::default();

        let write_seq = gate.next_seq();
        let discard_seq = gate.next_seq();

        execute_draft_discard(&gate, discard_seq, &store, 1, &[]).unwrap();
        let written = execute_draft_write(
            &gate,
            write_seq,
            &store,
            1,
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
                1,
                &sample_draft("edited"),
                None,
                Some(&legacy_path),
            )
            .unwrap()
        );
        assert!(!legacy_path.exists());
        assert_eq!(store.list_pending_drafts().unwrap().len(), 1);

        let discard_seq = gate.next_seq();
        execute_draft_discard(&gate, discard_seq, &store, 1, &[]).unwrap();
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
                1,
                &sample_draft("fresh-doc"),
                None,
                None,
            )
            .unwrap()
        );
        // 晚到的旧清理任务不得删除更新的 session-1.json，但仍应清理已逻辑放弃的旧 legacy 路径。
        execute_draft_discard(
            &gate,
            discard_seq,
            &store,
            1,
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
        let mut session = DocumentSession::new(1, Settings::default());
        session.store = Some(store.clone());
        let write_seq = session.draft_gate.next_seq();
        assert!(
            execute_draft_write(
                &session.draft_gate,
                write_seq,
                &store,
                1,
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
            1,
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
            .save_window_draft(1, &sample_draft("saved-doc"))
            .unwrap();
        store
            .save_window_draft(2, &sample_draft("other-window"))
            .unwrap();
        store.save_draft(&sample_draft("recovered-source")).unwrap();
        let mut session = DocumentSession::new(1, Settings::default());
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
            .save_window_draft(1, &sample_draft("saved-doc"))
            .unwrap();
        let gate = DraftIoGate::default();
        let discard_seq = gate.next_seq();
        let new_write_seq = gate.next_seq();

        execute_draft_discard(&gate, discard_seq, &store, 1, &[]).unwrap();
        assert!(store.list_pending_drafts().unwrap().is_empty());
        assert!(
            execute_draft_write(
                &gate,
                new_write_seq,
                &store,
                1,
                &sample_draft("fresh-doc"),
                None,
                None,
            )
            .unwrap()
        );
        assert_eq!(store.list_pending_drafts().unwrap()[0].1.source, "fresh-doc");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn closing_untouched_window_preserves_unclaimed_recovery_draft() {
        let (root, store) = temp_store("unclaimed-draft");
        store
            .save_window_draft(1, &sample_draft("previous-run"))
            .unwrap();
        let mut session = DocumentSession::new(1, Settings::default());
        session.store = Some(store.clone());

        session.discard_draft_sync();

        assert_eq!(store.list_pending_drafts().unwrap()[0].1.source, "previous-run");
        let _ = fs::remove_dir_all(root);
    }
}
