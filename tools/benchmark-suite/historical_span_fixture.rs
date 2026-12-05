use std::sync::Arc;

#[derive(Default)]
struct ShadowIdentity(usize);

type Shadow = Arc<ShadowIdentity>;
type ShadowRange = (Shadow, u64, u64);
pub(super) struct Plan(host::ByCopy<ShadowRange>, u32);
pub(super) type Slot = Option<(usize, u64, u64)>;

pub(super) struct Fixture {
    shadows: Vec<Shadow>,
    ranges: HeapRanges<Shadow>,
    index: Option<SpanIndex>,
}

impl Fixture {
    pub(super) fn new(copies: usize) -> Self {
        Self {
            shadows: (0..copies).map(|id| Arc::new(ShadowIdentity(id))).collect(),
            ranges: HeapRanges::default(),
            index: start_index(),
        }
    }

    pub(super) fn update(&mut self, slot: u32, range: Slot) {
        let range = range.map(|(id, start, end)| (Arc::clone(&self.shadows[id]), start, end));
        apply(&mut self.ranges, &mut self.index, slot, range);
    }

    pub(super) fn indexed(&self) -> bool {
        self.index.is_some()
    }

    pub(super) fn plan(&mut self) -> Plan {
        if let Some(index) = &mut self.index {
            if let Some(value) = publish_index(&self.ranges, index) {
                return value;
            }
            self.index = None;
        }
        full_fold(&self.ranges)
    }
}

pub(super) fn canonical(Plan(spans, views): Plan) -> (Vec<(usize, u64, u64)>, u32) {
    let mut spans: Vec<_> = spans
        .into_values()
        .map(|(shadow, start, end)| (shadow.0, start, end))
        .collect();
    spans.sort_unstable();
    (spans, views)
}
