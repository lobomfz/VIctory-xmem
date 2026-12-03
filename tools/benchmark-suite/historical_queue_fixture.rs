use std::collections::{BTreeMap, HashSet};

#[derive(Default)]
pub(super) struct TextureQueue {
    slots: BTreeMap<u32, Waiting>,
    active: HashSet<u32>,
    held: BTreeMap<u32, u64>,
    #[allow(dead_code)] // Older revisions have no cursor.
    stream_cursor: Option<u32>,
}

pub(super) type Selections = Vec<(u32, u64)>;

impl TextureQueue {
    pub(super) fn set(&mut self, slot: u32, due: u64, written: u64, write: u64, state: u32) {
        self.slots.insert(
            slot,
            Waiting {
                due,
                written,
                write,
                looks: (state % 3) as u8,
                mapped: 0,
                checked: (0, 0, 0, 0, 0, None),
                since: 0,
                waited: false,
                away: 0,
            },
        );
        if state.is_multiple_of(17) {
            self.active.insert(slot);
        }
        if state.is_multiple_of(23) {
            self.held.insert(slot, write);
        }
    }

    pub(super) fn budgeted(&self) -> bool {
        BUDGETED
            && std::env::var_os("VICTORY_TEXTURE_STREAM_FRAME").is_some_and(|value| value == "1")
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
            let (due, _) = self.scan(frame, true);
            let mut selected = Self::in_order(due, self.slots.len(), frame);
            selected
                .retain(|(slot, _)| !self.active.contains(slot) && !self.held.contains_key(slot));
            selected.truncate(max);
            return (selected, self.slots.len(), None);
        }
        let limit = texture_stream_micros(interval, self.slots.len(), room);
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
                selected.push((slot, write));
            }
        }
        (selected, visited, Some(limit))
    }
}
