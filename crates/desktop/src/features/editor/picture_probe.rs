//! 编辑器内图片头尺寸探测、批处理更新与延迟重排队列。

use std::{collections::HashSet, path::PathBuf};

use gpui::*;
use pumice_storage::{ResolvedPicture, image_size};

use super::{EditorView, picture::PictureHost};

const MAX_PICTURE_SIZE_CACHE: usize = 2048;

impl EditorView {
    pub(super) fn resolved_picture_size(&self, target: &str) -> Option<(u32, u32)> {
        if target.trim_start().starts_with("data:")
            && let Some(cached) = self.resolve_data_uri(target)
        {
            return cached.and_then(|entry| entry.size);
        }
        let resolved = self.resolve_picture(target)?;
        match resolved {
            ResolvedPicture::Local(path) => self.picture.sizes.borrow().get(&path).copied().flatten(),
            ResolvedPicture::DataUri { bytes, .. } => pumice_storage::image_size_of(&bytes),
            ResolvedPicture::Remote(_) => None,
        }
    }

    /// 载入或解析完成后，在后台线程批量预探测全篇本地图片文件头尺寸，避免滚动至图片时发生尺寸突变。
    pub(super) fn spawn_all_picture_probes(&self, cx: &mut Context<Self>) {
        let Some(syntax) = self.editor.analysis() else {
            return;
        };
        let mut paths = Vec::new();
        let mut probing = self.picture.probing.borrow_mut();
        let sizes = self.picture.sizes.borrow();
        for pic in &syntax.pictures {
            if let Some(ResolvedPicture::Local(path)) = self.resolve_picture(&pic.target)
                && !sizes.contains_key(&path)
                && probing.insert(path.clone())
            {
                paths.push(path);
            }
        }
        drop(sizes);
        drop(probing);
        if paths.is_empty() {
            return;
        }
        let generation = self.editor.generation;
        cx.spawn(async move |weak, cx| {
            let probed = cx
                .background_executor()
                .spawn(async move {
                    paths
                        .into_iter()
                        .map(|path| {
                            let size = image_size(&path);
                            (path, size)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            _ = weak.update(cx, |this, cx| {
                if this.editor.generation != generation {
                    return;
                }
                this.apply_picture_size_updates(probed, cx);
            });
        })
        .detach();
    }

    fn apply_picture_size_updates(
        &mut self,
        probed: Vec<(PathBuf, Option<(u32, u32)>)>,
        cx: &mut Context<Self>,
    ) {
        let mut changed_paths = HashSet::new();
        {
            let mut sizes = self.picture.sizes.borrow_mut();
            let mut probing = self.picture.probing.borrow_mut();
            if sizes.len() + probed.len() > MAX_PICTURE_SIZE_CACHE {
                sizes.clear();
            }
            for (path, size) in probed {
                probing.remove(&path);
                if sizes.insert(path.clone(), size) != Some(size) {
                    changed_paths.insert(path);
                }
            }
        }
        if changed_paths.is_empty() {
            return;
        }
        if !self.editor.source {
            let mut affected_items = Vec::new();
            let mut touches_table = false;
            if let Some(syntax) = self.editor.analysis() {
                for pic in &syntax.pictures {
                    if let Some(ResolvedPicture::Local(path)) = self.resolve_picture(&pic.target)
                        && changed_paths.contains(&path)
                    {
                        if syntax
                            .tables
                            .iter()
                            .any(|t| t.start <= pic.range.start && pic.range.end <= t.end)
                        {
                            touches_table = true;
                        }
                        affected_items.push(self.editor.item_at(pic.range.start));
                    }
                }
            }
            if touches_table {
                self.table.unlock_widths();
            }
            affected_items.sort_unstable();
            affected_items.dedup();
            if !affected_items.is_empty() {
                let anchor = self.editor.scrollbar_drag.is_none().then(|| self.capture_viewport_anchor());
                let width = self.fallback_content_width();
                for ix in affected_items {
                    if ix < self.editor.list_len() {
                        let est = self.estimate_item_height(ix, width);
                        self.editor.heights.invalidate(ix, Some(est));
                        self.editor.list.splice(ix..ix + 1, 1);
                    }
                }
                if let Some(anchor) = anchor {
                    self.restore_viewport_anchor(anchor);
                }
            }
        }
        cx.notify();
    }

    /// 若本帧渲染收集到了新的待探测图片，仅触发一次 `window.defer` 调度。
    pub(super) fn take_picture_probe_trigger(&self) -> bool {
        if (!self.picture.pending_probes.borrow().is_empty()
            || !self.picture.pending_relayouts.borrow().is_empty())
            && !self.picture.probe_scheduled.replace(true)
        {
            true
        } else {
            false
        }
    }

    /// 排空渲染阶段收集的未缓存图片路径与尺寸突变重排请求。
    pub(super) fn flush_picture_probes(&mut self, cx: &mut Context<Self>) {
        self.picture.probe_scheduled.set(false);
        let relayout_offsets: Vec<usize> = self.picture.pending_relayouts.borrow_mut().drain(..).collect();
        if !relayout_offsets.is_empty() && !self.editor.source {
            let mut affected = Vec::new();
            for start in relayout_offsets {
                affected.push(self.editor.item_at(start));
                if let Some(picture) = self.editor.view_syntax().and_then(|md| {
                    md.pictures_in(start..start.saturating_add(1))
                        .find(|pic| pic.range.start == start)
                }) {
                    // 展开时预览归末行，异步获得尺寸后重排末行所在页。
                    let end = picture.range.end.saturating_sub(1).max(start);
                    affected.extend([self.editor.item_at(end), self.editor.item_for_caret(end)]);
                    let (doc, _) = self.editor.view();
                    let first = doc.line_start(doc.line_at(start));
                    let last = doc.line_start(doc.line_at(end));
                    self.editor
                        .picture_wraps
                        .borrow_mut()
                        .retain(|line, _| !(first..=last).contains(line));
                }
            }
            affected.sort_unstable();
            affected.dedup();
            let anchor = self.editor.scrollbar_drag.is_none().then(|| self.capture_viewport_anchor());
            let width = self.fallback_content_width();
            let mut any = false;
            for ix in affected {
                if ix < self.editor.list_len() {
                    let est = self.estimate_item_height(ix, width);
                    self.editor.heights.invalidate(ix, Some(est));
                    self.editor.list.splice(ix..ix + 1, 1);
                    any = true;
                }
            }
            if let Some(anchor) = anchor {
                self.restore_viewport_anchor(anchor);
            }
            if any {
                cx.notify();
            }
        }
        let paths: Vec<PathBuf> = self.picture.pending_probes.borrow_mut().drain(..).collect();
        if paths.is_empty() {
            return;
        }
        let generation = self.editor.generation;
        cx.spawn(async move |weak, cx| {
            let probed = cx
                .background_executor()
                .spawn(async move {
                    paths
                        .into_iter()
                        .map(|path| {
                            let size = image_size(&path);
                            (path, size)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            _ = weak.update(cx, |this, cx| {
                if this.editor.generation != generation {
                    return;
                }
                this.apply_picture_size_updates(probed, cx);
            });
        })
        .detach();
    }
}
