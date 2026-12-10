//! Undo / redo stacks for the editor.
//!
//! Models `openpencil-shell-core::document`'s `History` +
//! `DocumentSnapshot` pair, retargeted onto the canonical document
//! model: a snapshot is a deep copy of the editable subset —
//! `PenDocument` (which now carries the node tree, pages, variables
//! and themes) plus the selection and active-page index.
//!
//! In shell-core the snapshot had a separate `var_table` field because
//! variables lived outside the node model; here they are part of
//! `PenDocument`, so cloning the document captures them automatically
//! (spec §5.2 — single canonical document model, no second table).
//!
//! Mutators push onto `past` BEFORE a transactional edit; this task is
//! types-only (Task 4.5 ports the mutator `impl`s).

use crate::history_snapshot::{SharedComponents, SharedDoc};
use crate::node_id::NodeId;
use crate::selection::SelectionState;
use crate::state::EditorState;
use crate::EditorCommand;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

/// Largest number of undo entries kept. Past this the oldest entry is
/// dropped (`VecDeque::pop_front`) — matches shell-core's cap.
pub const HISTORY_CAP: usize = 100;

/// Snapshot of the editor state covered by undo / redo.
///
/// Holds a **structurally-shared** view of the canonical document
/// ([`SharedDoc`] — top-level nodes shared by `Arc` across adjacent
/// snapshots) and the component prototypes ([`SharedComponents`]) plus
/// the transient registries whose behavior depends on document edits.
/// A variable-table edit can therefore be undone the same way a node
/// edit can, and component promotion stays in sync with the persisted
/// `reusable` flag. See [`crate::history_snapshot`] for the sharing +
/// copy-on-write rules; snapshots materialize back to an owned
/// `PenDocument` on every restore.
#[derive(Debug, Clone, PartialEq)]
pub struct EditorSnapshot {
    /// The canonical document at snapshot time, shared at top-level-node
    /// granularity.
    pub doc: SharedDoc,
    /// Selection at snapshot time.
    pub selection: SelectionState,
    /// Active page index at snapshot time.
    pub active_page_index: usize,
    /// Runtime component registry mirrored from reusable document nodes
    /// and explicit component commands, shared by `Arc` per prototype.
    pub components: SharedComponents,
    /// `MergeAppState` ownership map (`key → owning plan_idx`) at
    /// snapshot time. Must travel with the snapshot: doc.state is
    /// restored on undo / batch rollback, so ownership left behind
    /// would mark keys as generation-owned that the restored document
    /// no longer carries — later merges would be silently skipped or
    /// mis-resolved against a stale owner.
    pub app_state_owner: std::collections::BTreeMap<String, usize>,
    /// Primary fill-variable cache at snapshot time. The cache is
    /// document-derived but must round-trip with undo when an edit changes
    /// which authored fill occupies index 0.
    pub fill_refs: HashMap<NodeId, String>,
    /// Stroke-variable companion to [`Self::fill_refs`]. Keeping both caches
    /// together prevents a history restore from producing asymmetric token
    /// resolution state.
    pub stroke_refs: HashMap<NodeId, String>,
    /// Document revision at snapshot time. Restoring it lets undo back
    /// to a saved snapshot clear the dirty marker naturally.
    pub revision: u64,
}

/// Editor undo / redo stacks. `VecDeque` so the over-cap eviction is an
/// O(1) `pop_front` rather than an O(n) `Vec::remove(0)`.
#[derive(Debug, Clone, Default)]
pub struct History {
    pub past: VecDeque<EditorSnapshot>,
    pub future: VecDeque<EditorSnapshot>,
    pub(crate) last_batch: Option<(Arc<()>, u64)>,
    defer_cap_depth: usize,
}

impl History {
    /// An empty history — no undo, no redo.
    pub fn new() -> Self {
        Self::default()
    }

    /// True when there is at least one undo entry.
    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    /// True when there is at least one redo entry.
    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }

    fn enforce_cap(&mut self) {
        while self.past.len() > HISTORY_CAP {
            self.past.pop_front();
        }
    }
}

/// Groups consecutive undoable commands from one producer. Keeping the
/// batch on the producer lets it be dropped on cancellation without
/// affecting local edits or another producer's commands.
#[derive(Default)]
pub struct UndoBatch {
    depth: usize,
    token: Option<Arc<()>>,
}

impl UndoBatch {
    pub fn begin(&mut self) {
        self.depth += 1;
    }

    pub fn end(&mut self) {
        self.depth = self.depth.saturating_sub(1);
        if self.depth == 0 {
            self.token = None;
        }
    }

    pub fn apply(&mut self, state: &mut EditorState, cmd: EditorCommand) -> bool {
        if self.depth == 0 || matches!(cmd, EditorCommand::Undo | EditorCommand::Redo) {
            return state.apply(cmd);
        }

        let past_len = state.history.past.len();
        let revision = state.revision;
        let continues_before = self.token.as_ref().is_some_and(|token| {
            state
                .history
                .last_batch
                .as_ref()
                .is_some_and(|(last, rev)| Arc::ptr_eq(last, token) && *rev == revision)
        });
        let pre_if_needed = (!continues_before).then(|| state.snapshot_for_history());
        // Let the command own validation, rollback, and revision updates.
        // Delay eviction so coalescing cannot cost an older undo entry.
        state.with_deferred_cap(|state| {
            let applied = state.apply(cmd);
            let history = &mut state.history;
            if history.past.len() > past_len {
                let token = self.token.get_or_insert_with(|| Arc::new(()));
                history
                    .past
                    .truncate(past_len + usize::from(!continues_before));
                history.last_batch = Some((Arc::clone(token), state.revision));
            } else if state.revision != revision {
                let token = self.token.get_or_insert_with(|| Arc::new(()));
                if !continues_before {
                    if let Some(pre) = pre_if_needed {
                        history.past.push_back(pre);
                        history.future.clear();
                    }
                }
                history.last_batch = Some((Arc::clone(token), state.revision));
            }
            applied
        })
    }
}

impl EditorState {
    /// Snapshot the editor's undoable state without pushing it.
    ///
    /// The snapshot covers the document, selection, active page, component
    /// registry, and transient variable-reference caches. View-only UI state
    /// such as collapsed layers is intentionally excluded.
    pub fn snapshot_for_history(&self) -> EditorSnapshot {
        // After an undo, the redo back is the state we came from and therefore
        // the closest sharing anchor. Normal forward editing falls through to
        // the previous undo entry.
        let anchor = self
            .history
            .future
            .back()
            .or_else(|| self.history.past.back());
        self.snapshot_for_history_with_anchor(anchor)
    }

    /// [`snapshot_for_history`](Self::snapshot_for_history) with an explicit
    /// adjacent snapshot whose unchanged top-level subtrees may be shared.
    pub fn snapshot_for_history_with_anchor(
        &self,
        anchor: Option<&EditorSnapshot>,
    ) -> EditorSnapshot {
        EditorSnapshot {
            doc: SharedDoc::capture(&self.doc, anchor.map(|snapshot| &snapshot.doc)),
            selection: self.selection.clone(),
            active_page_index: self.ui.active_page_index,
            components: SharedComponents::capture(
                &self.components,
                anchor.map(|snapshot| &snapshot.components),
            ),
            app_state_owner: self.app_state_owner.clone(),
            fill_refs: self.ui.variables.fill_refs.clone(),
            stroke_refs: self.ui.variables.stroke_refs.clone(),
            revision: self.revision,
        }
    }

    /// Push a snapshot onto the undo stack, clear redo, and enforce the cap.
    pub(crate) fn with_deferred_cap<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        struct Guard<'a>(&'a mut EditorState);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.history.defer_cap_depth = self.0.history.defer_cap_depth.saturating_sub(1);
                if self.0.history.defer_cap_depth == 0 {
                    self.0.history.enforce_cap();
                }
            }
        }
        self.history.defer_cap_depth += 1;
        let guard = Guard(self);
        f(guard.0)
    }

    pub fn history_push_past(&mut self, snapshot: EditorSnapshot) {
        self.history_push_count = self.history_push_count.saturating_add(1);
        self.history.past.push_back(snapshot);
        if self.history.defer_cap_depth == 0 {
            self.history.enforce_cap();
            self.history.last_batch = None;
        }
        self.history.future.clear();
        self.mark_document_changed();
    }

    /// Push the current state before a transactional edit.
    pub fn commit_history(&mut self) {
        let snapshot = self.snapshot_for_history();
        self.history_push_past(snapshot);
    }

    /// Materialize and restore all undoable editor state from a snapshot.
    pub(crate) fn restore(&mut self, snapshot: EditorSnapshot) {
        self.doc = snapshot.doc.materialize();
        self.selection = snapshot.selection;
        self.ui.active_page_index = snapshot.active_page_index;
        self.components = snapshot.components.materialize();
        self.app_state_owner = snapshot.app_state_owner;
        self.ui.variables.fill_refs = snapshot.fill_refs;
        self.ui.variables.stroke_refs = snapshot.stroke_refs;
        self.revision = snapshot.revision;
        self.sync_dirty_flag();
    }

    /// Undo the last change. Returns false when the undo stack is empty.
    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.history.past.pop_back() else {
            return false;
        };
        self.history.last_batch = None;
        let current = self.snapshot_for_history_with_anchor(Some(&previous));
        self.history.future.push_back(current);
        self.restore(previous);
        true
    }

    /// Redo the last undone change. Returns false when redo is empty.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.history.future.pop_back() else {
            return false;
        };
        self.history.last_batch = None;
        let current = self.snapshot_for_history_with_anchor(Some(&next));
        self.history.past.push_back(current);
        self.restore(next);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_history_has_no_undo_or_redo() {
        let h = History::new();
        assert!(!h.can_undo());
        assert!(!h.can_redo());
    }

    fn insert(name: &str, page_id: Option<String>) -> EditorCommand {
        EditorCommand::InsertSubtree {
            nodes: vec![serde_json::from_value(serde_json::json!({
                "type": "rectangle", "id": "rect", "name": name, "width": 10, "height": 10,
            }))
            .unwrap()],
            parent_id: NodeId::NONE,
            page_id,
        }
    }

    #[test]
    fn nested_and_failed_commands_keep_one_batch_without_evicting_older_undo() {
        let mut state = EditorState::new();
        for i in 0..HISTORY_CAP - 1 {
            assert!(state.apply(insert(&i.to_string(), None)));
        }
        let before = state.doc.clone();
        let mut batch = UndoBatch::default();
        batch.begin();
        assert!(batch.apply(&mut state, insert("first", None)));
        batch.begin();
        assert!(!batch.apply(
            &mut state,
            EditorCommand::Batch {
                commands: vec![
                    insert("rolled back", None),
                    insert("invalid page", Some("missing".into())),
                ],
            },
        ));
        assert!(batch.apply(&mut state, insert("second", None)));
        batch.end();
        assert!(batch.apply(&mut state, insert("third", None)));
        batch.end();

        assert_eq!(state.active_children().len(), HISTORY_CAP + 2);
        let after = state.doc.clone();
        assert!(state.undo());
        assert_eq!(state.doc, before);
        assert!(state.redo());
        assert_eq!(state.doc, after);
        for _ in 0..HISTORY_CAP {
            assert!(state.undo());
        }
        assert!(state.active_children().is_empty());
        assert!(!state.undo());
    }

    #[test]
    fn empty_batch_preserves_redo_and_interleaved_edits_break_the_batch() {
        let mut state = EditorState::new();
        assert!(state.apply(insert("standalone", None)));
        assert!(state.undo());
        let mut batch = UndoBatch::default();
        batch.end();
        batch.begin();
        batch.end();
        assert!(state.redo());

        batch.begin();
        assert!(batch.apply(&mut state, insert("before local edit", None)));
        assert!(state.apply(insert("local edit", None)));
        assert!(batch.apply(&mut state, insert("after local edit", None)));
        drop(batch);
        assert!(state.apply(insert("after cancellation", None)));
        for len in (0..5).rev() {
            assert!(state.undo());
            assert_eq!(state.active_children().len(), len);
        }
    }

    #[test]
    fn batch_groups_theme_preset_app_state_and_survives_interleaved_rollback() {
        use jian_ops_schema::state::{PrimitiveType, StateEntry, StateType};
        use std::collections::BTreeMap;

        let counter_state = || {
            BTreeMap::from([(
                "counter".to_string(),
                StateEntry {
                    kind: StateType::Primitive(PrimitiveType::Int),
                    default: Some(serde_json::json!(0)),
                    description: None,
                    persist: None,
                },
            )])
        };

        for preseed_app_state in [false, true] {
            let mut state = EditorState::new();
            if preseed_app_state {
                state.doc.state = Some(counter_state());
            }
            let before = state.doc.clone();
            let mut batch = UndoBatch::default();
            batch.begin();
            assert!(batch.apply(
                &mut state,
                EditorCommand::MergeThemePreset {
                    variables: BTreeMap::new(),
                    themes: BTreeMap::from([("mode".to_string(), vec!["light".to_string()])]),
                },
            ));
            assert!(batch.apply(&mut state, insert("first", None)));
            assert!(batch.apply(
                &mut state,
                EditorCommand::MergeAppState {
                    plan_idx: 0,
                    state: counter_state(),
                },
            ));
            assert!(!state.apply(EditorCommand::Batch {
                commands: vec![
                    insert("roll back", None),
                    insert("reject", Some("missing".into())),
                ],
            }));
            assert!(batch.apply(&mut state, insert("second", None)));
            batch.end();

            let after = state.doc.clone();
            assert!(state.undo());
            assert_eq!(state.doc, before);
            assert!(!state.history.can_undo());
            assert!(state.redo());
            assert_eq!(state.doc, after);
        }
    }

    #[test]
    fn full_cap_interleaved_rollback_preserves_batch_and_oldest_undo() {
        let mut state = EditorState::new();
        for i in 0..HISTORY_CAP - 1 {
            assert!(state.apply(insert(&i.to_string(), None)));
        }
        let before = state.doc.clone();
        let mut batch = UndoBatch::default();
        batch.begin();
        assert!(batch.apply(&mut state, insert("first", None)));
        assert_eq!(state.history.past.len(), HISTORY_CAP);
        assert!(!state.apply(EditorCommand::Batch {
            commands: vec![
                insert("roll back", None),
                insert("reject", Some("missing".into())),
            ],
        }));
        assert_eq!(state.history.past.len(), HISTORY_CAP);
        assert!(batch.apply(&mut state, insert("second", None)));
        batch.end();

        let after = state.doc.clone();
        assert!(state.undo());
        assert_eq!(state.doc, before);
        assert!(state.redo());
        assert_eq!(state.doc, after);
        for _ in 0..HISTORY_CAP {
            assert!(state.undo());
        }
        assert!(state.active_children().is_empty());
        assert!(!state.undo());
    }

    #[test]
    fn batch_groups_design_md_and_revision_only_edits_across_undo_redo() {
        use crate::pen_node_ext::PenNodeExt;
        use std::collections::BTreeMap;

        let mut state = EditorState::new();
        let before = state.doc.clone();
        let mut batch = UndoBatch::default();
        batch.begin();
        assert!(batch.apply(
            &mut state,
            EditorCommand::SetDesignMd {
                spec: Box::new(crate::design_md::parse_design_md("# Test")),
            },
        ));
        assert!(batch.apply(&mut state, insert("first", None)));
        let first_id = state.active_children()[0].id_str().to_string();
        // Revision-only mutation (no direct history_push_past) between
        // history-pushing commands must not split the batch.
        assert!(batch.apply(
            &mut state,
            EditorCommand::SetThemes {
                themes: BTreeMap::from([("mode".to_string(), vec!["dark".to_string()])]),
                replace: false,
            },
        ));
        assert!(batch.apply(&mut state, insert("second", None)));
        assert!(batch.apply(
            &mut state,
            EditorCommand::DeleteNode {
                node_id: NodeId::new(first_id),
                page_id: None,
            },
        ));
        batch.end();

        let after = state.doc.clone();
        assert_eq!(state.active_children().len(), 1);
        assert!(state.undo());
        assert_eq!(state.doc, before);
        assert!(!state.history.can_undo());
        assert!(state.redo());
        assert_eq!(state.doc, after);
    }

    #[test]
    fn noop_merge_app_state_batch_preserves_redo_and_clean_state() {
        use jian_ops_schema::state::{PrimitiveType, StateEntry, StateType};
        use std::collections::BTreeMap;

        let mut state = EditorState::new();
        assert!(state.apply(insert("seed", None)));
        assert!(state.undo());
        state.doc.state = Some(BTreeMap::from([(
            "owned".to_string(),
            StateEntry {
                kind: StateType::Primitive(PrimitiveType::Int),
                default: Some(serde_json::json!(1)),
                description: None,
                persist: None,
            },
        )]));
        state.mark_saved_revision();
        let rev_before = state.document_revision();
        assert!(state.history.can_redo());

        for incoming in [
            BTreeMap::new(),
            BTreeMap::from([(
                "owned".to_string(),
                StateEntry {
                    kind: StateType::Primitive(PrimitiveType::Int),
                    default: Some(serde_json::json!(99)),
                    description: None,
                    persist: None,
                },
            )]),
        ] {
            assert!(state.apply(EditorCommand::Batch {
                commands: vec![EditorCommand::MergeAppState {
                    plan_idx: 0,
                    state: incoming,
                }],
            }));
            assert!(!state.is_dirty());
            assert_eq!(state.document_revision(), rev_before);
            assert!(!state.history.can_undo());
            assert!(state.history.can_redo());
        }
    }

    #[test]
    fn deferred_cap_guard_enforces_cap_on_panic_unwind() {
        let mut state = EditorState::new();
        for i in 0..HISTORY_CAP {
            assert!(state.apply(insert(&i.to_string(), None)));
        }
        assert_eq!(state.history.past.len(), HISTORY_CAP);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            state.with_deferred_cap(|state| {
                assert!(state.apply(insert("over-cap", None)));
                assert_eq!(state.history.past.len(), HISTORY_CAP + 1);
                panic!("simulated unwind");
            });
        }));
        assert!(result.is_err());
        assert_eq!(state.history.defer_cap_depth, 0);
        assert_eq!(state.history.past.len(), HISTORY_CAP);
    }
}
