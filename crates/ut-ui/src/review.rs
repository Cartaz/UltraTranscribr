//! Meeting review: edits, drafts, autosave and the geometry of the virtualized segment list.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use iced::advanced::graphics::text::Paragraph;
use iced::advanced::text::{self, Paragraph as _};
use iced::widget::{self, scrollable, text_editor};
use iced::{Font, Pixels, Size, Task, alignment};
use serde_json::Value;
use ut_core::meeting_alignment::{ReviewSegment, speaker_label};
use ut_core::models::{ReviewDraftEdit, session_title};
use ut_core::review_timeline::ReviewTimeline;
use ut_infra::controller::AppController;
use ut_infra::meeting_store::LoadedMeeting;

use crate::state::{ChoiceItem, Message, ReviewLayoutMode};

pub const LIST_HEIGHT: f32 = 570.0;
pub const INDEX_ROW: f32 = 66.0;
pub const ROW_PADDING: f32 = 10.0;
pub const ROW_HEADER: f32 = 36.0;
pub const ROW_GAP: f32 = 6.0;
pub const EDITOR_PADDING: f32 = 6.0;
pub const EDITOR_SIZE: f32 = 15.0;
pub const NOTE_SIZE: f32 = 12.0;
const EDITOR_MIN: f32 = 54.0;
/// Rows kept ready above and below the visible ones.
const OVERSCAN: usize = 4;

const CHECKPOINT_DELAY: Duration = Duration::from_millis(250);
const AUTOSAVE_DELAY: Duration = Duration::from_millis(350);

#[derive(Debug, Clone)]
pub enum ReviewMsg {
    SetMode(ReviewLayoutMode),
    ToggleFollow,
    Scrolled(scrollable::Viewport),
    IndexScrolled(scrollable::Viewport),
    Select(usize),
    Edit(usize, text_editor::Action),
    SetSpeaker(usize, ChoiceItem),
    EditName(String, String),
    CommitName(String),
    Undo,
    Redo,
    SaveNow,
    CheckpointDue(u64),
    SaveDue(u64),
    CheckpointDone(String, Result<(), String>),
    WriteDone(String, ReviewWrite, Result<Arc<LoadedMeeting>, String>),
    ToggleRaw,
    ToggleConflicts,
    RerunSpeakers(String),
    Rerun,
    Export(&'static str),
    ExportPicked(String, &'static str, Option<std::path::PathBuf>),
}

/// One change to the stored review; writes run one at a time, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum ReviewWrite {
    Texts(BTreeMap<usize, ReviewDraftEdit>),
    /// Segment index, its review key and the speaker.
    Speaker(usize, String, String),
    Name(String, String),
    Undo,
    Redo,
}

impl ReviewWrite {
    fn run(&self, ctrl: &AppController, id: &str) -> Result<(), String> {
        match self {
            Self::Texts(edits) => ctrl.meetings.edit_review_segments(id, edits),
            Self::Speaker(index, key, speaker) => ctrl
                .meetings
                .set_review_speaker_override(id, *index, key, speaker),
            Self::Name(speaker, name) => ctrl.meetings.set_speaker_name(id, speaker, name),
            Self::Undo => ctrl.meetings.undo_review(id, false),
            Self::Redo => ctrl.meetings.undo_review(id, true),
        }
    }
}

/// What the rest of the application must do after a review transition.
#[derive(Debug, PartialEq)]
pub enum ReviewEffect {
    Toast(String),
    /// Every edit is safe: the meeting asked for in the meantime can be opened.
    Open(String),
}

pub struct SpeakerEntry {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Copy)]
struct RowHeight {
    editor: f32,
    note: f32,
}

pub struct ReviewState {
    pub loaded: Option<Arc<LoadedMeeting>>,
    pub speakers: Vec<SpeakerEntry>,
    pub name_drafts: BTreeMap<String, String>,
    pub quality_notice: bool,
    pub recovered_drafts: String,

    pub mode: ReviewLayoutMode,
    pub following: bool,
    pub selected: usize,
    pub raw_expanded: bool,
    pub conflicts_expanded: bool,
    pub rerun_speakers: String,
    pub active: Vec<usize>,
    pub list_id: widget::Id,
    pub index_id: widget::Id,

    edits: BTreeMap<usize, String>,
    owner: String,
    revision: i64,
    checkpoint_seq: u64,
    save_seq: u64,
    writing: bool,
    queue: VecDeque<ReviewWrite>,
    save_error: bool,
    draft_error: bool,
    pending_open: Option<String>,

    timeline: ReviewTimeline,
    editors: HashMap<usize, text_editor::Content>,
    pane_width: f32,
    heights: Vec<RowHeight>,
    measured: Vec<bool>,
    /// Bumped whenever the meeting on screen is replaced.
    generation: u64,
    offsets: Vec<f32>,
    list_offset: f32,
    index_offset: f32,
}

impl Default for ReviewState {
    fn default() -> Self {
        Self {
            loaded: None,
            speakers: Vec::new(),
            name_drafts: BTreeMap::new(),
            quality_notice: false,
            recovered_drafts: String::new(),
            mode: ReviewLayoutMode::Compact,
            following: true,
            selected: 0,
            raw_expanded: false,
            conflicts_expanded: false,
            rerun_speakers: "0".to_string(),
            active: Vec::new(),
            list_id: widget::Id::unique(),
            index_id: widget::Id::unique(),
            edits: BTreeMap::new(),
            owner: uuid::Uuid::new_v4().simple().to_string(),
            revision: 0,
            checkpoint_seq: 0,
            save_seq: 0,
            writing: false,
            queue: VecDeque::new(),
            save_error: false,
            draft_error: false,
            pending_open: None,
            timeline: ReviewTimeline::default(),
            editors: HashMap::new(),
            pane_width: 500.0,
            heights: Vec::new(),
            measured: Vec::new(),
            generation: 0,
            offsets: vec![0.0],
            list_offset: 0.0,
            index_offset: 0.0,
        }
    }
}

impl ReviewState {
    // ---- Content ----

    pub fn id(&self) -> Option<&str> {
        self.loaded.as_ref().map(|m| m.session.id.as_str())
    }

    pub fn title(&self) -> String {
        self.loaded
            .as_ref()
            .map(|m| session_title(&m.session))
            .unwrap_or_default()
    }

    pub fn segments(&self) -> &[ReviewSegment] {
        self.loaded
            .as_ref()
            .map(|m| m.metadata.review_segments.as_slice())
            .unwrap_or_default()
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn text_of(&self, index: usize) -> &str {
        self.edits
            .get(&index)
            .or_else(|| self.segments().get(index).map(|s| &s.text))
            .map(String::as_str)
            .unwrap_or_default()
    }

    pub fn editor(&self, index: usize) -> Option<&text_editor::Content> {
        self.editors.get(&index)
    }

    pub fn is_dirty(&self) -> bool {
        !self.edits.is_empty()
    }

    pub fn is_saving(&self) -> bool {
        self.writing || !self.queue.is_empty()
    }

    /// Names typed but not confirmed.
    fn has_pending_names(&self) -> bool {
        self.name_drafts.iter().any(|(id, draft)| {
            self.speakers
                .iter()
                .any(|s| &s.id == id && s.label != *draft)
        })
    }

    pub fn is_settled(&self) -> bool {
        !self.is_dirty() && !self.is_saving() && !self.has_pending_names()
    }

    pub fn can_undo(&self) -> bool {
        self.is_dirty()
            || self
                .loaded
                .as_ref()
                .is_some_and(|m| !m.metadata.review_undo.is_empty())
    }

    pub fn can_redo(&self) -> bool {
        self.loaded
            .as_ref()
            .is_some_and(|m| !m.metadata.review_redo.is_empty())
    }

    pub fn has_save_error(&self) -> bool {
        self.save_error || self.draft_error
    }

    pub fn status(&self) -> &'static str {
        if self.save_error {
            "Errore di salvataggio · modifiche conservate, riprova"
        } else if self.draft_error {
            "Errore protezione bozza · riprova il salvataggio"
        } else if !self.recovered_drafts.is_empty() {
            "Bozze recuperate da verificare"
        } else if self.is_dirty() || self.is_saving() {
            "Salvataggio in corso…"
        } else if self.has_pending_names() {
            "Nome non ancora salvato"
        } else {
            "Tutte le modifiche salvate"
        }
    }

    /// Loads a meeting (or nothing) and returns what the user should know about its drafts.
    pub fn open(
        &mut self,
        loaded: Option<LoadedMeeting>,
        quality_notice: bool,
    ) -> Option<&'static str> {
        self.open_arc(loaded.map(Arc::new), quality_notice)
    }

    /// Loads an `Arc`-wrapped meeting (e.g. returned from a background reader) without re-wrapping.
    pub fn open_arc(
        &mut self,
        loaded: Option<Arc<LoadedMeeting>>,
        quality_notice: bool,
    ) -> Option<&'static str> {
        self.edits.clear();
        self.name_drafts.clear();
        self.queue.clear();
        self.save_error = false;
        self.pending_open = None;
        self.selected = 0;
        self.active.clear();
        self.raw_expanded = false;
        self.conflicts_expanded = false;
        self.list_offset = 0.0;
        self.index_offset = 0.0;
        self.editors.clear();
        self.quality_notice = quality_notice;
        self.draft_error = false;
        self.recovered_drafts.clear();
        // Timers of the previous meeting are void.
        self.checkpoint_seq += 1;
        self.save_seq += 1;

        let mut notice = None;
        if let Some(loaded) = &loaded {
            self.rerun_speakers = loaded.metadata.num_speakers.to_string();
            self.edits = loaded.review_drafts.clone();
            self.draft_error = loaded.draft_recovery_error.is_some();
            self.recovered_drafts = describe_conflicts(&loaded.draft_conflicts);
            notice = if self.draft_error {
                Some("Non è stato possibile recuperare le bozze; il testo salvato è disponibile")
            } else if !self.recovered_drafts.is_empty() {
                Some(
                    "Alcune bozze si riferiscono a segmenti cambiati: sono conservate per il recupero",
                )
            } else if !self.edits.is_empty() {
                Some("Recuperate le correzioni non ancora confermate")
            } else {
                None
            };
        }
        self.loaded = loaded;
        self.generation += 1;
        self.rebuild(None);
        notice
    }

    /// Replaces the stored meeting, keeping position and unsaved edits.
    pub fn reload(&mut self, loaded: LoadedMeeting) {
        self.replace(Arc::new(loaded));
    }

    fn replace(&mut self, loaded: Arc<LoadedMeeting>) {
        // An edit must not move to another segment; its draft stays stored for recovery.
        let prev = self.loaded.clone();
        if let Some(old) = &prev {
            self.edits
                .retain(|&index, _| old.review_keys.get(index) == loaded.review_keys.get(index));
        }
        self.loaded = Some(loaded);
        self.generation += 1;
        self.rebuild(prev.as_deref());
    }

    /// Keeps what is not stored yet before the segments on screen are replaced: text becomes a
    /// draft, names and speakers are written. Returns why one of these was refused.
    pub fn store_before_reload(&mut self, ctrl: &AppController) -> Result<Option<String>, String> {
        let Some(id) = self.id().map(str::to_string) else {
            return Ok(None);
        };
        self.store_drafts(ctrl)?;
        self.enqueue_names();
        let mut refused = None;
        for write in std::mem::take(&mut self.queue) {
            if matches!(write, ReviewWrite::Name(..) | ReviewWrite::Speaker(..))
                && let Err(e) = write.run(ctrl, &id)
            {
                refused = Some(e);
            }
        }
        Ok(refused)
    }

    fn store_drafts(&mut self, ctrl: &AppController) -> Result<(), String> {
        let Some(id) = self.id().map(str::to_string) else {
            return Ok(());
        };
        self.revision += 1;
        ctrl.save_meeting_drafts(&id, &self.drafts(), &self.owner, self.revision)
    }

    pub fn close(&mut self) {
        self.open(None, false);
    }

    /// Refreshes everything derived from the loaded meeting.
    /// When `prev` has the same segment count, only rows whose text or note changed are invalidated
    /// instead of re-shaping all segments synchronously on the UI thread.
    fn rebuild(&mut self, prev: Option<&LoadedMeeting>) {
        let mut ids = BTreeSet::new();
        if let Some(loaded) = &self.loaded {
            let is_speaker = |id: &str| id.starts_with("SPEAKER_");
            ids.extend(
                loaded
                    .metadata
                    .speaker_names
                    .keys()
                    .filter(|k| is_speaker(k))
                    .cloned(),
            );
            for seg in &loaded.metadata.review_segments {
                ids.extend(
                    [&seg.speaker_override, &seg.speaker_id]
                        .into_iter()
                        .flatten()
                        .filter(|s| is_speaker(s))
                        .cloned(),
                );
            }
            self.speakers = ids
                .into_iter()
                .map(|id| SpeakerEntry {
                    label: speaker_label(Some(&id), &loaded.metadata.speaker_names),
                    id,
                })
                .collect();
        } else {
            self.speakers.clear();
        }
        let count = self.segments().len();
        let same_shape = prev.is_some_and(|old| {
            old.metadata.review_segments.len() == count
                && self.heights.len() == count
                && self.measured.len() == count
        });
        let same_times = same_shape
            && prev.is_some_and(|old| {
                old.metadata
                    .review_segments
                    .iter()
                    .zip(self.segments())
                    .all(|(a, b)| a.start == b.start && a.end == b.end)
            });
        if !same_times {
            self.timeline =
                ReviewTimeline::from_intervals(self.segments().iter().map(|s| (s.start, s.end)));
        }
        self.edits.retain(|index, _| *index < count);
        self.selected = self.selected.min(count.saturating_sub(1));
        self.editors.retain(|index, _| *index < count);
        self.sync_editors();

        if same_shape && let Some(old) = prev {
            let mut changed_indices = Vec::new();
            let old_segs = &old.metadata.review_segments;
            let new_segs = self.segments();
            let new_keys = self.loaded.as_ref().map(|m| &m.review_keys);
            for i in 0..count {
                // A changed key drops the draft that was measured in place of the text.
                if old_segs[i].text != new_segs[i].text
                    || old.review_keys.get(i) != new_keys.and_then(|k| k.get(i))
                    || segment_note_differs(&old_segs[i], &new_segs[i])
                {
                    changed_indices.push(i);
                }
            }
            if !changed_indices.is_empty() {
                for i in changed_indices {
                    self.heights[i] = self.estimate_row(i);
                    self.measured[i] = false;
                }
                self.layout();
            }
        } else {
            self.invalidate_heights();
        }
    }

    /// Realigns open editors with text changed elsewhere (undo, reload).
    fn sync_editors(&mut self) {
        let stale: Vec<usize> = self
            .editors
            .iter()
            .filter(|(index, content)| content_text(content) != self.text_of(**index))
            .map(|(index, _)| *index)
            .collect();
        for index in stale {
            let content = text_editor::Content::with_text(self.text_of(index));
            self.editors.insert(index, content);
        }
    }

    /// Measures any unmeasured rows in `range` using exact font shaping, updating layout if needed.
    fn measure_range(&mut self, range: Range<usize>) -> bool {
        let mut any_changed = false;
        for index in range {
            if index < self.measured.len() && !self.measured[index] {
                let exact = self.measure_row(index);
                self.measured[index] = true;
                // The editor height is used on its own: keep it exact even when the row's
                // total (all the layout depends on) did not move.
                let before = std::mem::replace(&mut self.heights[index], exact);
                any_changed |= (row_height(exact) - row_height(before)).abs() > 0.5;
            }
        }
        if any_changed {
            self.layout();
        }
        any_changed
    }

    /// Keeps an editor ready (and exact row heights measured) for every row that can be drawn.
    ///
    /// Rows measured above the top of the list change its scroll range: the list is scrolled by
    /// the same amount (the returned task), so the rows on screen stay where they are.
    pub fn prepare_rows(&mut self) -> Task<Message> {
        let mut scroll = Task::none();
        if self.mode != ReviewLayoutMode::Columns {
            let before = self.list_offset;
            let anchor = (before > 0.0).then(|| {
                let row = self
                    .offsets
                    .partition_point(|y| *y <= before)
                    .saturating_sub(1);
                (row, before - self.offsets[row])
            });
            for _ in 0..3 {
                let rows = self.visible_rows();
                if !self.measure_range(rows) {
                    break;
                }
                if let Some((row, into)) = anchor {
                    let max = (self.offsets.last().copied().unwrap_or(0.0) - LIST_HEIGHT).max(0.0);
                    self.list_offset = (self.offsets[row] + into).min(max);
                }
            }
            if (self.list_offset - before).abs() > 0.5 {
                scroll = widget::operation::scroll_to(
                    self.list_id.clone(),
                    scrollable::AbsoluteOffset {
                        x: 0.0,
                        y: self.list_offset,
                    },
                );
            }
        } else if self.selected < self.segments().len() {
            self.measure_range(self.selected..self.selected + 1);
        }
        let wanted: BTreeSet<usize> = match self.mode {
            ReviewLayoutMode::Columns => std::iter::once(self.selected)
                .filter(|i| *i < self.segments().len())
                .collect(),
            _ => self.visible_rows().collect(),
        };
        self.editors.retain(|index, _| wanted.contains(index));
        for index in wanted {
            if !self.editors.contains_key(&index) {
                let content = text_editor::Content::with_text(self.text_of(index));
                self.editors.insert(index, content);
            }
        }
        scroll
    }

    // ---- Geometry ----

    pub fn set_pane_width(&mut self, width: f32) {
        if (self.pane_width - width).abs() >= 1.0 {
            self.pane_width = width;
            self.invalidate_heights();
        }
    }

    fn spacing(&self) -> f32 {
        if self.mode == ReviewLayoutMode::Document {
            2.0
        } else {
            8.0
        }
    }

    fn text_width(&self) -> f32 {
        (self.pane_width - 2.0 * (ROW_PADDING + EDITOR_PADDING)).max(120.0)
    }

    fn estimate_row(&self, index: usize) -> RowHeight {
        let width = self.text_width();
        let editor =
            estimate_text_height(self.text_of(index), EDITOR_SIZE, width) + 2.0 * EDITOR_PADDING;
        let note = self
            .segments()
            .get(index)
            .filter(|s| has_segment_note(s))
            .and_then(segment_note)
            .map(|note| estimate_text_height(&note, NOTE_SIZE, width) + ROW_GAP)
            .unwrap_or(0.0);
        RowHeight {
            editor: editor.max(EDITOR_MIN),
            note,
        }
    }

    fn measure_row(&self, index: usize) -> RowHeight {
        let width = self.text_width();
        let editor = measure(self.text_of(index), EDITOR_SIZE, width) + 2.0 * EDITOR_PADDING;
        let note = self
            .segments()
            .get(index)
            .filter(|s| has_segment_note(s))
            .and_then(segment_note)
            .map(|note| measure(&note, NOTE_SIZE, width) + ROW_GAP)
            .unwrap_or(0.0);
        RowHeight {
            editor: editor.max(EDITOR_MIN),
            note,
        }
    }

    fn invalidate_heights(&mut self) {
        let count = self.segments().len();
        self.heights = (0..count).map(|index| self.estimate_row(index)).collect();
        self.measured.clear();
        self.measured.resize(count, false);
        self.layout();
    }

    fn layout(&mut self) {
        let spacing = self.spacing();
        let mut y = 0.0;
        self.offsets.clear();
        self.offsets.push(0.0);
        for row in &self.heights {
            y += row_height(*row) + spacing;
            self.offsets.push(y);
        }
        let max = (y - LIST_HEIGHT).max(0.0);
        self.list_offset = self.list_offset.min(max);
    }

    pub fn row_height(&self, index: usize) -> f32 {
        self.heights.get(index).copied().map_or(0.0, row_height)
    }

    pub fn editor_height(&self, index: usize) -> f32 {
        self.heights.get(index).map_or(EDITOR_MIN, |h| h.editor)
    }

    /// Rows to draw, with the blank space that stands for the others.
    pub fn visible_rows(&self) -> Range<usize> {
        window(&self.offsets, self.list_offset, LIST_HEIGHT)
    }

    pub fn space_before(&self, rows: &Range<usize>) -> f32 {
        self.offsets.get(rows.start).copied().unwrap_or(0.0)
    }

    pub fn space_after(&self, rows: &Range<usize>) -> f32 {
        let total = self.offsets.last().copied().unwrap_or(0.0);
        total - self.offsets.get(rows.end).copied().unwrap_or(total)
    }

    pub fn visible_index(&self) -> Range<usize> {
        let count = self.segments().len();
        let first = (self.index_offset / INDEX_ROW).floor() as usize;
        let shown = (LIST_HEIGHT / INDEX_ROW).ceil() as usize;
        first.saturating_sub(OVERSCAN).min(count)..(first + shown + OVERSCAN).min(count)
    }

    // ---- Playback ----

    /// Highlights what is being played; scrolls to it while following.
    pub fn set_position(&mut self, seconds: f64) -> Task<Message> {
        let active = self.timeline.at(seconds);
        if active == self.active {
            return Task::none();
        }
        self.active = active;
        self.follow()
    }

    pub fn follow(&mut self) -> Task<Message> {
        let Some(&index) = self.active.first().filter(|_| self.following) else {
            return Task::none();
        };
        self.selected = index;
        let (id, top, height, current) = if self.mode == ReviewLayoutMode::Columns {
            (
                self.index_id.clone(),
                index as f32 * INDEX_ROW,
                INDEX_ROW,
                self.index_offset,
            )
        } else {
            // Rows above the target still hold estimates: measure the ones that will show, so
            // the target is placed where it will really be drawn.
            for _ in 0..3 {
                let top = self.offsets.get(index).copied().unwrap_or(0.0);
                let target = contain(top, self.row_height(index), self.list_offset);
                let rows = window(&self.offsets, target, LIST_HEIGHT);
                if !self.measure_range(rows.start.min(index)..rows.end.max(index + 1)) {
                    break;
                }
            }
            (
                self.list_id.clone(),
                self.offsets.get(index).copied().unwrap_or(0.0),
                self.row_height(index),
                self.list_offset,
            )
        };
        let target = contain(top, height, current);
        if (target - current).abs() < 1.0 {
            return Task::none();
        }
        if self.mode == ReviewLayoutMode::Columns {
            self.index_offset = target;
        } else {
            self.list_offset = target;
        }
        widget::operation::scroll_to(id, scrollable::AbsoluteOffset { x: 0.0, y: target })
    }

    fn scrolled(&mut self, viewport: scrollable::Viewport, index_list: bool) {
        self.scrolled_to(viewport.absolute_offset().y, index_list);
    }

    fn scrolled_to(&mut self, offset: f32, index_list: bool) {
        let known = if index_list {
            &mut self.index_offset
        } else {
            &mut self.list_offset
        };
        // Reaching the position playback asked for is not a user gesture.
        if (*known - offset).abs() > 1.5 {
            *known = offset;
            self.following = false;
        }
    }

    // ---- Edits ----

    fn edit(&mut self, index: usize, action: text_editor::Action) -> Task<Message> {
        self.following = false;
        self.selected = index;
        let is_edit = action.is_edit();
        let Some(content) = self.editors.get_mut(&index) else {
            return Task::none();
        };
        content.perform(action);
        if !is_edit {
            return Task::none();
        }
        let text = content_text(content);
        let Some(segment) = self.segments().get(index) else {
            return Task::none();
        };
        if text == segment.text {
            self.edits.remove(&index);
        } else {
            self.edits.insert(index, text);
        }
        self.heights[index] = self.measure_row(index);
        if index < self.measured.len() {
            self.measured[index] = true;
        }
        self.layout();
        Task::batch([self.schedule_checkpoint(), self.schedule_save()])
    }

    fn schedule_checkpoint(&mut self) -> Task<Message> {
        self.checkpoint_seq += 1;
        later(
            CHECKPOINT_DELAY,
            ReviewMsg::CheckpointDue(self.checkpoint_seq),
        )
    }

    pub fn schedule_save(&mut self) -> Task<Message> {
        self.save_seq += 1;
        later(AUTOSAVE_DELAY, ReviewMsg::SaveDue(self.save_seq))
    }

    fn drafts(&self) -> BTreeMap<usize, ReviewDraftEdit> {
        let Some(loaded) = &self.loaded else {
            return BTreeMap::new();
        };
        self.edits
            .iter()
            .filter_map(|(&index, text)| {
                Some((
                    index,
                    ReviewDraftEdit {
                        text: text.clone(),
                        base_text: loaded.metadata.review_segments.get(index)?.text.clone(),
                        review_key: loaded.review_keys.get(index)?.clone(),
                    },
                ))
            })
            .collect()
    }

    fn checkpoint(&mut self, ctrl: &Arc<AppController>) -> Task<Message> {
        let Some(id) = self.id().map(str::to_string) else {
            return Task::none();
        };
        self.revision += 1;
        let (ctrl, drafts, owner, revision) = (
            Arc::clone(ctrl),
            self.drafts(),
            self.owner.clone(),
            self.revision,
        );
        let target = id.clone();
        background(
            move || ctrl.save_meeting_drafts(&target, &drafts, &owner, revision),
            move |result| {
                Message::Review(ReviewMsg::CheckpointDone(
                    id,
                    result.and_then(std::convert::identity),
                ))
            },
        )
    }

    fn enqueue(&mut self, write: ReviewWrite) {
        self.queue.push_back(write);
    }

    fn enqueue_texts(&mut self) {
        if self.is_dirty() {
            self.enqueue(ReviewWrite::Texts(self.drafts()));
        }
    }

    fn forget_saved(&mut self, saved: &BTreeMap<usize, ReviewDraftEdit>) {
        self.edits
            .retain(|index, text| saved.get(index).map(|e| &e.text) != Some(text));
    }

    fn enqueue_names(&mut self) {
        if self.has_pending_names() {
            for (speaker, name) in self.name_drafts.clone() {
                self.enqueue(ReviewWrite::Name(speaker, name));
            }
        }
    }

    /// Starts the next write unless one is running.
    fn pump(&mut self, ctrl: &Arc<AppController>) -> Task<Message> {
        if self.writing {
            return Task::none();
        }
        let Some(id) = self.id().map(str::to_string) else {
            return Task::none();
        };
        let Some(write) = self.queue.pop_front() else {
            return Task::none();
        };
        self.writing = true;
        let (ctrl, target, op) = (Arc::clone(ctrl), id.clone(), write.clone());
        background(
            move || {
                op.run(&ctrl, &target)?;
                ctrl.get_meeting(&target)
                    .map(Arc::new)
                    .ok_or_else(|| "Riunione non trovata.".to_string())
            },
            move |result| {
                Message::Review(ReviewMsg::WriteDone(
                    id,
                    write,
                    result.and_then(std::convert::identity),
                ))
            },
        )
    }

    pub fn cancel_pending_open(&mut self) {
        self.pending_open = None;
    }

    /// Opens another meeting as soon as the edits of this one are stored.
    pub fn request_open(&mut self, id: &str, ctrl: &Arc<AppController>) -> Option<Task<Message>> {
        if self.is_settled() {
            return None;
        }
        self.pending_open = Some(id.to_string());
        self.enqueue_texts();
        self.enqueue_names();
        Some(self.pump(ctrl))
    }

    fn write_done(
        &mut self,
        id: &str,
        write: &ReviewWrite,
        result: Result<Arc<LoadedMeeting>, String>,
        effects: &mut Vec<ReviewEffect>,
    ) -> Task<Message> {
        self.writing = false;
        if self.id() != Some(id) {
            return Task::none();
        }
        let is_history = matches!(write, ReviewWrite::Undo | ReviewWrite::Redo);
        let mut task = Task::none();
        match result {
            Ok(loaded) => {
                if let ReviewWrite::Texts(saved) = write {
                    self.forget_saved(saved);
                }
                if let ReviewWrite::Name(speaker, name) = write
                    && self.name_drafts.get(speaker) == Some(name)
                {
                    self.name_drafts.remove(speaker);
                }
                self.save_error = false;
                self.replace(loaded);
                task = self.schedule_checkpoint();
            }
            // A refused undo stored nothing: pending writes continue.
            Err(e) if is_history => effects.push(ReviewEffect::Toast(e)),
            Err(e) => {
                self.save_error = true;
                // An undo behind a failed save would revert an older change.
                self.queue
                    .retain(|w| !matches!(w, ReviewWrite::Undo | ReviewWrite::Redo));
                let message = if self.pending_open.take().is_some() {
                    "Cambio riunione annullato: salvataggio non riuscito, modifiche conservate"
                        .to_string()
                } else {
                    format!("Salvataggio non riuscito: {e}")
                };
                effects.push(ReviewEffect::Toast(message));
            }
        }
        if !self.queue.is_empty() || self.save_error {
            return task;
        }
        if self.is_dirty() {
            return Task::batch([task, self.schedule_save()]);
        }
        if let Some(next) = self.pending_open.take() {
            effects.push(ReviewEffect::Open(next));
        }
        task
    }

    /// Stores what is still unsaved before the process exits.
    pub fn flush(&mut self, ctrl: &AppController) -> Result<(), String> {
        let Some(id) = self.id().map(str::to_string) else {
            return Ok(());
        };
        self.enqueue_names();
        while let Some(write) = self.queue.pop_front() {
            write.run(ctrl, &id)?;
            if let ReviewWrite::Name(speaker, _) = &write {
                self.name_drafts.remove(speaker);
            }
            if let ReviewWrite::Texts(saved) = &write {
                self.forget_saved(saved);
            }
        }
        if !self.is_dirty() {
            return Ok(());
        }
        self.store_drafts(ctrl)?;
        ReviewWrite::Texts(self.drafts()).run(ctrl, &id)?;
        self.edits.clear();
        self.revision += 1;
        ctrl.save_meeting_drafts(&id, &BTreeMap::new(), &self.owner, self.revision)
    }

    /// Handles what concerns the review alone; `effects` collects the rest.
    pub fn update(
        &mut self,
        message: ReviewMsg,
        ctrl: &Arc<AppController>,
        effects: &mut Vec<ReviewEffect>,
    ) -> Task<Message> {
        match message {
            ReviewMsg::SetMode(mode) => {
                self.mode = mode;
                self.layout();
                self.follow()
            }
            ReviewMsg::ToggleFollow => {
                self.following = !self.following;
                self.follow()
            }
            ReviewMsg::Scrolled(viewport) => {
                self.scrolled(viewport, false);
                Task::none()
            }
            ReviewMsg::IndexScrolled(viewport) => {
                self.scrolled(viewport, true);
                Task::none()
            }
            ReviewMsg::Select(index) => {
                self.following = false;
                self.selected = index;
                Task::none()
            }
            ReviewMsg::Edit(index, action) => self.edit(index, action),
            ReviewMsg::SetSpeaker(index, choice) => {
                let key = self
                    .loaded
                    .as_ref()
                    .and_then(|m| m.review_keys.get(index).cloned());
                if let Some(key) = key {
                    self.enqueue(ReviewWrite::Speaker(index, key, choice.value));
                }
                self.pump(ctrl)
            }
            ReviewMsg::EditName(speaker, name) => {
                self.name_drafts.insert(speaker, name);
                Task::none()
            }
            ReviewMsg::CommitName(speaker) => {
                let Some(name) = self.name_drafts.get(&speaker).cloned() else {
                    return Task::none();
                };
                self.enqueue(ReviewWrite::Name(speaker, name));
                self.pump(ctrl)
            }
            ReviewMsg::Undo => {
                // The text being typed is the change to undo: store it first.
                self.enqueue_texts();
                self.enqueue(ReviewWrite::Undo);
                self.pump(ctrl)
            }
            ReviewMsg::Redo => {
                self.enqueue_texts();
                self.enqueue(ReviewWrite::Redo);
                self.pump(ctrl)
            }
            ReviewMsg::SaveNow => {
                self.save_error = false;
                self.enqueue_texts();
                self.enqueue_names();
                Task::batch([self.checkpoint(ctrl), self.pump(ctrl)])
            }
            ReviewMsg::CheckpointDue(seq) if seq == self.checkpoint_seq => self.checkpoint(ctrl),
            ReviewMsg::SaveDue(seq) if seq == self.save_seq && !self.writing => {
                self.enqueue_texts();
                self.pump(ctrl)
            }
            ReviewMsg::CheckpointDue(_) | ReviewMsg::SaveDue(_) => Task::none(),
            ReviewMsg::CheckpointDone(id, result) => {
                if self.id() == Some(id.as_str()) {
                    self.draft_error = result.is_err();
                    if let Err(e) = result {
                        tracing::error!("Bozza della revisione non salvata: {e}");
                    }
                }
                Task::none()
            }
            ReviewMsg::WriteDone(id, write, result) => {
                let done = self.write_done(&id, &write, result, effects);
                Task::batch([done, self.pump(ctrl)])
            }
            ReviewMsg::ToggleRaw => {
                self.raw_expanded = !self.raw_expanded;
                Task::none()
            }
            ReviewMsg::ToggleConflicts => {
                self.conflicts_expanded = !self.conflicts_expanded;
                Task::none()
            }
            ReviewMsg::RerunSpeakers(value) => {
                self.rerun_speakers = value;
                Task::none()
            }
            ReviewMsg::Rerun | ReviewMsg::Export(_) | ReviewMsg::ExportPicked(..) => Task::none(),
        }
    }
}

fn later(delay: Duration, message: ReviewMsg) -> Task<Message> {
    Task::future(async move {
        tokio::time::sleep(delay).await;
        Message::Review(message)
    })
}

/// Runs blocking work off the UI thread.
pub fn background<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    map: impl FnOnce(Result<T, String>) -> Message + Send + 'static,
) -> Task<Message> {
    Task::future(async move {
        map(tokio::task::spawn_blocking(work)
            .await
            .map_err(|e| e.to_string()))
    })
}

/// The text with plain newlines, whatever line ending was pasted.
fn content_text(content: &text_editor::Content) -> String {
    let lines: Vec<_> = content.lines().map(|line| line.text).collect();
    lines.join("\n")
}

fn row_height(row: RowHeight) -> f32 {
    2.0 * ROW_PADDING + ROW_HEADER + ROW_GAP + row.editor + row.note
}

fn estimate_text_height(content: &str, size: f32, width: f32) -> f32 {
    let line_height = size * 1.3;
    let chars_per_line = (width / (size * 0.50)).floor().max(1.0) as usize;
    let mut lines: usize = 0;
    for raw_line in content.split('\n') {
        let len = raw_line.chars().count();
        lines += if len == 0 {
            1
        } else {
            len.div_ceil(chars_per_line)
        };
    }
    lines.max(1) as f32 * line_height
}

#[inline]
fn has_segment_note(seg: &ReviewSegment) -> bool {
    seg.uncertain
        || seg.overlap_speakers.len() > 1
        || !seg.alignment_warnings.is_empty()
        || seg.quality_issues.is_some()
}

#[inline]
fn segment_note_differs(a: &ReviewSegment, b: &ReviewSegment) -> bool {
    a.uncertain != b.uncertain
        || a.overlap_speakers != b.overlap_speakers
        || a.alignment_warnings != b.alignment_warnings
        || a.quality_issues != b.quality_issues
}

fn measure(content: &str, size: f32, width: f32) -> f32 {
    let paragraph = Paragraph::with_text(text::Text {
        content,
        bounds: Size::new(width, f32::INFINITY),
        size: Pixels(size),
        line_height: text::LineHeight::default(),
        font: Font::DEFAULT,
        align_x: text::Alignment::Left,
        align_y: alignment::Vertical::Top,
        shaping: text::Shaping::Advanced,
        wrapping: text::Wrapping::Word,
    });
    paragraph.min_bounds().height
}

/// Rows intersecting the viewport, plus the overscan.
fn window(offsets: &[f32], top: f32, height: f32) -> Range<usize> {
    let count = offsets.len().saturating_sub(1);
    let first = offsets.partition_point(|y| *y <= top).saturating_sub(1);
    let end = offsets.partition_point(|y| *y < top + height).min(count);
    first.saturating_sub(OVERSCAN).min(count)..(end + OVERSCAN).min(count)
}

/// Smallest scroll that makes the row visible.
fn contain(top: f32, height: f32, current: f32) -> f32 {
    if top < current || height > LIST_HEIGHT {
        top
    } else if top + height > current + LIST_HEIGHT {
        top + height - LIST_HEIGHT
    } else {
        current
    }
}

fn describe_conflicts(conflicts: &[Value]) -> String {
    let field = |row: &Value, key: &str| {
        row.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    conflicts
        .iter()
        .map(|row| {
            let index = row
                .get("index")
                .and_then(Value::as_u64)
                .map_or("?".to_string(), |i| (i + 1).to_string());
            format!(
                "Intervento precedente {index}\nTesto di riferimento: {}\nBozza recuperata: {}",
                field(row, "base_text"),
                field(row, "text")
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn reason_note(reason: &str) -> Option<&'static str> {
    Some(match reason {
        "word_text_mismatch" => "Tempi incompleti: il testo completo è stato conservato",
        "segment_text_mismatch" => "Testo e tempi non coincidono: riascolta questo tratto",
        "degenerate_word_timing" | "invalid_word_timing" | "nonmonotonic_word_timing" => {
            "Tempi poco affidabili: verifica il cambio di voce"
        }
        "coarse_word_timing" => "Verifica la voce ascoltando questo tratto",
        "diarization_gap_bridged" => "Voce attribuita per continuità: verifica ascoltando",
        "manual_layout_preserved" => "Correzioni conservate durante il ricalcolo: verifica la voce",
        "approximate_recovered_timing" => {
            "Parole recuperate: tempi approssimativi, verifica audio e voce"
        }
        "repetition_loop" => "Ripetizione sospetta: riascolta questo tratto",
        "uncovered_audio" => "Audio senza testo riconosciuto: riascolta questo tratto",
        _ => return None,
    })
}

pub fn has_overlap(segment: &ReviewSegment) -> bool {
    segment.overlap_speakers.len() > 1
}

/// Why a segment deserves a second listen.
pub fn segment_note(segment: &ReviewSegment) -> Option<String> {
    let issues = segment
        .quality_issues
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|issue| issue.get("reason").and_then(Value::as_str));
    let mut notes: Vec<&str> = Vec::new();
    for reason in segment
        .alignment_warnings
        .iter()
        .map(String::as_str)
        .chain(issues)
    {
        if let Some(note) = reason_note(reason).filter(|n| !notes.contains(n)) {
            notes.push(note);
        }
    }
    if !notes.is_empty() {
        Some(notes.join("; "))
    } else if has_overlap(segment) {
        Some("Voci sovrapposte".to_string())
    } else {
        segment
            .uncertain
            .then(|| "Interlocutore incerto".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ut_infra::paths::AppPaths;

    fn segment(index: usize, text: &str) -> ReviewSegment {
        ReviewSegment {
            start: index as f64 * 2.0,
            end: index as f64 * 2.0 + 1.5,
            raw_text: text.to_string(),
            text: text.to_string(),
            speaker_id: Some(format!("SPEAKER_0{}", index % 2)),
            speaker_override: None,
            uncertain: false,
            speaker_candidates: Vec::new(),
            alignment: "segment".to_string(),
            source_segment_index: Some(index as i64),
            source_word_start: None,
            source_word_end: None,
            alignment_warnings: Vec::new(),
            overlap_speakers: Vec::new(),
            quality_issues: None,
            quality_recovery: None,
            alignment_recovery_text: None,
        }
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        ctrl: Arc<AppController>,
        id: String,
        review: ReviewState,
    }

    fn fixture(rows: usize) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let paths =
            AppPaths::from_roots(root.join("config"), root.join("data"), root.join("cache"));
        let ctrl = AppController::new(paths, root.to_path_buf());
        let id = ctrl
            .meetings
            .create("cohere-transcribe-2", "it", "file", "a.wav", "file", 2)
            .unwrap();
        let segments = (0..rows)
            .map(|i| segment(i, &format!("Intervento {i}")))
            .collect();
        ctrl.meetings
            .set_diarization(&id, Vec::new(), segments, None, Some(2))
            .unwrap();
        let mut review = ReviewState::default();
        review.open(ctrl.get_meeting(&id), false);
        let _ = review.prepare_rows();
        Fixture {
            _dir: dir,
            ctrl,
            id,
            review,
        }
    }

    impl Fixture {
        fn type_into(&mut self, index: usize, text: &str) {
            for c in text.chars() {
                let _ = self.review.edit(
                    index,
                    text_editor::Action::Edit(text_editor::Edit::Insert(c)),
                );
            }
        }

        /// Runs the queued writes the way the background task does.
        fn drain(&mut self) -> Vec<ReviewEffect> {
            let mut effects = Vec::new();
            while let Some(write) = self.review.queue.pop_front() {
                self.review.writing = true;
                let result = write.run(&self.ctrl, &self.id).and_then(|()| {
                    self.ctrl
                        .get_meeting(&self.id)
                        .map(Arc::new)
                        .ok_or_else(|| "Riunione non trovata.".to_string())
                });
                let id = self.id.clone();
                let _ = self.review.write_done(&id, &write, result, &mut effects);
            }
            effects
        }

        fn stored(&self, index: usize) -> String {
            self.ctrl
                .get_meeting(&self.id)
                .unwrap()
                .metadata
                .review_segments[index]
                .text
                .clone()
        }
    }

    #[test]
    fn typing_is_saved_and_undone_with_one_step() {
        let mut f = fixture(3);
        f.type_into(1, "Ah, ");
        assert_eq!(f.review.text_of(1), "Ah, Intervento 1");
        assert!(f.review.is_dirty());
        assert!(f.review.can_undo());
        f.review.enqueue_texts();
        f.review.enqueue(ReviewWrite::Undo);
        assert!(f.drain().is_empty());
        assert!(f.review.is_settled());
        assert_eq!(f.stored(1), "Intervento 1", "undo reverts the typed text");
        assert_eq!(f.review.editor(1).unwrap().text(), "Intervento 1");
        f.review.enqueue(ReviewWrite::Redo);
        f.drain();
        assert_eq!(f.stored(1), "Ah, Intervento 1");
        assert_eq!(f.review.editor(1).unwrap().text(), "Ah, Intervento 1");
    }

    #[test]
    fn the_editor_gives_back_the_text_it_shows() {
        let mut f = fixture(1);
        let _ = f.review.edit(
            0,
            text_editor::Action::Move(text_editor::Motion::DocumentEnd),
        );
        assert!(!f.review.is_dirty());
        let _ = f
            .review
            .edit(0, text_editor::Action::Edit(text_editor::Edit::Enter));
        f.type_into(0, "Fine");
        assert_eq!(f.review.text_of(0), "Intervento 0\nFine");
        let pasted = std::sync::Arc::new(" a\r\nb".to_string());
        let _ = f.review.edit(
            0,
            text_editor::Action::Edit(text_editor::Edit::Paste(pasted)),
        );
        assert_eq!(f.review.text_of(0), "Intervento 0\nFine a\nb");
        for text in ["", "a", "a\nb", "a\n", "a\n\n"] {
            let content: text_editor::Content = text_editor::Content::with_text(text);
            assert_eq!(content_text(&content), text);
        }
    }

    #[test]
    fn text_typed_during_a_save_is_kept() {
        let mut f = fixture(2);
        f.type_into(0, "A");
        f.review.enqueue_texts();
        let write = f.review.queue.pop_front().unwrap();
        f.review.writing = true;
        f.type_into(0, "B");
        write.run(&f.ctrl, &f.id).unwrap();
        let loaded = f.ctrl.get_meeting(&f.id).map(Arc::new).unwrap();
        let id = f.id.clone();
        let _ = f
            .review
            .write_done(&id, &write, Ok(loaded), &mut Vec::new());
        assert!(f.review.is_dirty());
        assert_eq!(f.review.text_of(0), "ABIntervento 0");
        f.review.enqueue_texts();
        f.drain();
        assert_eq!(f.stored(0), "ABIntervento 0");
    }

    #[test]
    fn another_meeting_opens_only_after_the_edits_are_stored() {
        let mut f = fixture(2);
        f.type_into(0, "X");
        let ctrl = Arc::clone(&f.ctrl);
        assert!(f.review.request_open("altra", &ctrl).is_some());
        // `request_open` already handed the write over to the background task.
        f.review.enqueue_texts();
        assert_eq!(f.drain(), vec![ReviewEffect::Open("altra".to_string())]);
        assert_eq!(f.stored(0), "XIntervento 0");
        assert!(f.review.request_open("altra", &ctrl).is_none());
    }

    #[test]
    fn a_typed_name_is_stored_before_leaving_the_meeting() {
        let mut f = fixture(2);
        let speaker = f.review.speakers[0].id.clone();
        f.review.name_drafts.insert(speaker.clone(), "Anna".into());
        assert!(!f.review.is_settled());
        let ctrl = Arc::clone(&f.ctrl);
        assert!(f.review.request_open("altra", &ctrl).is_some());
        f.review.enqueue_names();
        assert_eq!(f.drain(), vec![ReviewEffect::Open("altra".to_string())]);
        f.review.name_drafts.insert(speaker.clone(), "Bruno".into());
        f.review.writing = false;
        f.review.flush(&ctrl).unwrap();
        let names = ctrl.get_meeting(&f.id).unwrap().metadata.speaker_names;
        assert_eq!(names[&speaker], "Bruno");
        assert!(f.review.name_drafts.is_empty());
    }

    #[test]
    fn a_failed_save_keeps_the_edits_and_cancels_the_switch() {
        let mut f = fixture(2);
        f.type_into(0, "X");
        f.review.pending_open = Some("altra".to_string());
        f.review.enqueue(ReviewWrite::Undo);
        let write = ReviewWrite::Texts(f.review.drafts());
        let id = f.id.clone();
        let mut effects = Vec::new();
        let _ = f
            .review
            .write_done(&id, &write, Err("disco pieno".to_string()), &mut effects);
        assert!(f.review.has_save_error());
        assert!(f.review.is_dirty());
        assert!(f.review.queue.is_empty());
        assert!(f.review.pending_open.is_none());
        assert!(matches!(&effects[..], [ReviewEffect::Toast(_)]));
    }

    #[test]
    fn edits_never_move_to_another_segment_after_a_rerun() {
        let mut f = fixture(3);
        f.type_into(1, "bozza ");
        f.review
            .name_drafts
            .insert("SPEAKER_00".into(), "Anna".into());
        let keys = f.review.loaded.as_ref().unwrap().review_keys.clone();
        let stale = ReviewWrite::Texts(f.review.drafts());
        let speaker = ReviewWrite::Speaker(1, keys[1].clone(), "SPEAKER_00".into());
        // The rerun merges the first two segments: row 1 is now another one.
        let segments = vec![segment(0, "Intervento 0 1"), segment(2, "Intervento 2")];
        f.ctrl
            .meetings
            .set_diarization(&f.id, Vec::new(), segments, None, Some(2))
            .unwrap();
        assert!(stale.run(&f.ctrl, &f.id).is_err());
        assert!(speaker.run(&f.ctrl, &f.id).is_err());
        f.review.enqueue(speaker);
        let refused = f.review.store_before_reload(&f.ctrl).unwrap();
        assert!(refused.is_some(), "the assignment has no segment any more");
        f.review.open(f.ctrl.get_meeting(&f.id), false);
        assert!(f.review.is_settled());
        assert!(f.review.recovered_drafts.contains("bozza Intervento 1"));
        assert_eq!(f.stored(1), "Intervento 2");
        let names = f.ctrl.get_meeting(&f.id).unwrap().metadata.speaker_names;
        assert_eq!(names["SPEAKER_00"], "Anna");
    }

    #[test]
    fn drafts_survive_a_crash() {
        let mut f = fixture(2);
        f.type_into(1, "bozza ");
        f.review.revision += 1;
        f.ctrl
            .save_meeting_drafts(
                &f.id,
                &f.review.drafts(),
                &f.review.owner,
                f.review.revision,
            )
            .unwrap();
        let mut restarted = ReviewState::default();
        let notice = restarted.open(f.ctrl.get_meeting(&f.id), false);
        assert_eq!(
            notice,
            Some("Recuperate le correzioni non ancora confermate")
        );
        assert_eq!(restarted.text_of(1), "bozza Intervento 1");
        restarted.flush(&f.ctrl).unwrap();
        assert_eq!(f.stored(1), "bozza Intervento 1");
        assert!(f.ctrl.get_meeting(&f.id).unwrap().review_drafts.is_empty());
    }

    #[test]
    fn every_row_of_a_long_meeting_is_reachable() {
        let mut f = fixture(900);
        let total = f.review.space_after(&(0..0));
        let mut seen = BTreeSet::new();
        let mut y = 0.0;
        while y <= total {
            f.review.list_offset = y;
            let rows = f.review.visible_rows();
            assert!(rows.len() < 30, "only the visible rows are drawn");
            let height: f32 = rows.clone().map(|i| f.review.row_height(i) + 8.0).sum();
            let drawn = f.review.space_before(&rows) + height + f.review.space_after(&rows);
            assert!((drawn - total).abs() < 1.0, "the scroll range is stable");
            let _ = f.review.prepare_rows();
            assert!(rows.clone().all(|i| f.review.editor(i).is_some()));
            seen.extend(rows);
            y += LIST_HEIGHT;
        }
        assert_eq!(seen.len(), 900);
    }

    #[test]
    fn playback_scrolls_to_the_current_row_until_the_user_takes_over() {
        let mut f = fixture(200);
        let _ = f.review.set_position(300.5);
        assert_eq!(f.review.active, vec![150]);
        assert_eq!(f.review.selected, 150);
        assert!(f.review.visible_rows().contains(&150));
        f.review.scrolled_to(f.review.list_offset, false);
        assert!(f.review.following, "the scroll was not the user's");
        f.review.scrolled_to(0.0, false);
        assert!(!f.review.following);
        let _ = f.review.set_position(0.5);
        assert_eq!(f.review.active, vec![0]);
        assert_eq!(f.review.selected, 150);
    }

    #[test]
    fn rows_measured_above_the_view_do_not_move_the_rows_on_screen() {
        let mut f = fixture(200);
        // Wide letters: the estimate is short of the real height.
        let segments = (0..200).map(|i| segment(i, &"WWWW ".repeat(30))).collect();
        f.ctrl
            .meetings
            .set_diarization(&f.id, Vec::new(), segments, None, Some(2))
            .unwrap();
        f.review.reload(f.ctrl.get_meeting(&f.id).unwrap());
        let row = 120;
        f.review.list_offset = f.review.offsets[row] + 5.0;
        let estimated = f.review.list_offset;
        let _ = f.review.prepare_rows();
        assert!(
            (f.review.list_offset - estimated).abs() > 1.0,
            "rows above were measured taller"
        );
        assert!((f.review.list_offset - (f.review.offsets[row] + 5.0)).abs() < 0.5);
    }

    #[test]
    fn a_reload_with_new_times_moves_the_playback_highlight() {
        let mut f = fixture(3);
        let segments = (0..3)
            .map(|i| {
                let mut row = segment(i, &format!("Intervento {i}"));
                row.start += 100.0;
                row.end += 100.0;
                row
            })
            .collect();
        f.ctrl
            .meetings
            .set_diarization(&f.id, Vec::new(), segments, None, Some(2))
            .unwrap();
        f.review.reload(f.ctrl.get_meeting(&f.id).unwrap());
        let _ = f.review.set_position(100.5);
        assert_eq!(f.review.active, vec![0]);
    }

    #[test]
    fn a_dropped_draft_gives_its_row_back_the_stored_height() {
        let mut f = fixture(3);
        f.type_into(1, &"parola lunga ".repeat(40));
        let draft_height = f.review.row_height(1);
        // Same text, another segment: the draft no longer belongs to the row.
        let segments = (0..3)
            .map(|i| {
                let mut row = segment(i, &format!("Intervento {i}"));
                if i == 1 {
                    row.source_word_start = Some(7);
                }
                row
            })
            .collect();
        f.ctrl
            .meetings
            .set_diarization(&f.id, Vec::new(), segments, None, Some(2))
            .unwrap();
        f.review.reload(f.ctrl.get_meeting(&f.id).unwrap());
        let _ = f.review.prepare_rows();
        assert_eq!(f.review.text_of(1), "Intervento 1");
        assert!(f.review.row_height(1) < draft_height);
        assert_eq!(f.review.row_height(1), row_height(f.review.measure_row(1)));
    }

    #[test]
    fn notes_explain_why_a_segment_is_doubtful() {
        let mut row = segment(0, "x");
        assert_eq!(segment_note(&row), None);
        row.uncertain = true;
        assert_eq!(segment_note(&row).unwrap(), "Interlocutore incerto");
        row.overlap_speakers = vec!["SPEAKER_00".into(), "SPEAKER_01".into()];
        assert_eq!(segment_note(&row).unwrap(), "Voci sovrapposte");
        row.alignment_warnings = vec!["invalid_word_timing".into(), "ignoto".into()];
        row.quality_issues = Some(serde_json::json!([
            {"reason": "degenerate_word_timing"}, {"reason": "repetition_loop"}
        ]));
        assert_eq!(
            segment_note(&row).unwrap(),
            "Tempi poco affidabili: verifica il cambio di voce; \
             Ripetizione sospetta: riascolta questo tratto"
        );
    }
}
