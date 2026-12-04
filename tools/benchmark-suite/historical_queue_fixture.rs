use std::collections::{BTreeMap, BTreeSet, HashSet};

#[derive(Default)]
pub(super) struct TextureQueue {
    slots: BTreeMap<u32, Waiting>,
    active: HashSet<u32>,
    held: BTreeMap<u32, u64>,
    #[allow(dead_code)] // Older revisions have no cursor.
    stream_cursor: Cursor,
    stream_ready: ReadyIndex,
    #[allow(dead_code)]
    by_due: BTreeSet<(u64, u32)>,
    #[allow(dead_code)]
    kinds: [u64; 4],
}

pub(super) type Selections = Vec<(u32, u64)>;

impl TextureQueue {
    pub(super) fn set(&mut self, slot: u32, due: u64, written: u64, write: u64, state: u32) {
        self.upsert(
            slot,
            due,
            written,
            write,
            (state % 3) as u8,
            state.is_multiple_of(17),
            state.is_multiple_of(23),
            true,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn upsert(
        &mut self,
        slot: u32,
        due: u64,
        written: u64,
        write: u64,
        looks: u8,
        active: bool,
        held: bool,
        track_ready: bool,
    ) {
        if let Some(old) = self.slots.get(&slot) {
            self.by_due.remove(&(old.due, slot));
            if track_ready {
                update_ready(&mut self.stream_ready, slot, old.due, old.written, false);
            }
        }
        self.slots.insert(
            slot,
            Waiting {
                due,
                written,
                write,
                looks,
                mapped: 0,
                checked: (0, 0, 0, 0, 0, None),
                since: 0,
                waited: false,
                away: 0,
            },
        );
        self.by_due.insert((due, slot));
        if track_ready {
            update_ready(&mut self.stream_ready, slot, due, written, true);
        }
        self.kinds[0] = self.slots.len() as u64;
        if active {
            self.active.insert(slot);
        } else {
            self.active.remove(&slot);
        }
        if held {
            self.held.insert(slot, write);
        } else {
            self.held.remove(&slot);
        }
    }

    pub(super) fn remove(&mut self, slot: u32, track_ready: bool) {
        self.active.remove(&slot);
        self.held.remove(&slot);
        if let Some(old) = self.slots.remove(&slot) {
            self.by_due.remove(&(old.due, slot));
            if track_ready {
                update_ready(&mut self.stream_ready, slot, old.due, old.written, false);
            }
        }
        self.kinds[0] = self.slots.len() as u64;
    }

    pub(super) fn set_active(&mut self, slot: u32, active: bool) {
        if active {
            self.active.insert(slot);
        } else {
            self.active.remove(&slot);
        }
    }

    pub(super) fn clear_state(&mut self) {
        self.slots.clear();
        self.active.clear();
        self.held.clear();
        self.by_due.clear();
        self.kinds = [0; 4];
        self.stream_cursor = Default::default();
        self.stream_ready = Default::default();
    }

    pub(super) fn indexed_cursor(&self) -> bool {
        INDEXED_DUE_CURSOR
    }

    pub(super) fn budgeted(&self) -> bool {
        BUDGETED
            && std::env::var_os("VICTORY_TEXTURE_STREAM_FRAME").is_some_and(|value| value == "1")
    }

    pub(super) fn sample_due_backlog(&self, frame: u64) -> (usize, bool, usize) {
        sample_due(&self.by_due, self.slots.len(), frame)
    }

    pub(super) fn select(
        &mut self,
        frame: u64,
        max: usize,
        budgeted: bool,
        interval: u64,
        room: bool,
        already_spent: u64,
    ) -> (Selections, usize, Option<u64>) {
        if !budgeted {
            let (due, census) = self.scan(frame, true);
            let mut selected = Self::in_order(due, 4096, frame);
            selected
                .retain(|(slot, _)| !self.active.contains(slot) && !self.held.contains_key(slot));
            selected.truncate(max);
            let visited = if INDEXED_SCAN {
                census[1] as usize
            } else {
                self.slots.len()
            };
            return (selected, visited, None);
        }
        let (due_pending, _, _) = self.sample_due_backlog(frame);
        let limit = texture_stream_micros(interval, due_pending, room);
        if texture_stream_spent(frame, (frame, already_spent), limit).is_none() {
            return (Vec::new(), 0, Some(limit));
        }
        let mut selected = Vec::new();
        let mut visited = 0;
        // Exercise the real cursor until it has swept the queue once. The
        // fixture checks budget admission before the sweep; it spends no
        // wall-clock upload time inside the queue adapter.
        while selected.len() < max && visited < self.slots.len() {
            let (item, used) = self.stream_next(frame, self.slots.len() - visited);
            if used == 0 {
                break;
            }
            visited += used;
            if let Some((slot, write, _)) = item {
                self.active.insert(slot);
                selected.push((slot, write));
            }
        }
        for &(slot, _) in &selected {
            self.active.remove(&slot);
        }
        (selected, visited, Some(limit))
    }
}
