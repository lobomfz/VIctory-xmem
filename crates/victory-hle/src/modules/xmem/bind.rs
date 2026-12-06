use super::*;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Open,
    Replace,
    Close,
    Empty,
}

fn mode(physical: &Physical, op: &Op) -> Mode {
    match (physical.views.contains_key(&op.at), op.slice.is_some()) {
        (true, true) => Mode::Replace,
        (true, false) => Mode::Close,
        (false, true) => Mode::Open,
        (false, false) => Mode::Empty,
    }
}

fn compatible(first: &Op, next: &Op, n: usize) -> bool {
    first.at.checked_add(n * PAGE) == Some(next.at)
        && match (&first.slice, &next.slice) {
            (Some(a), Some(b)) => {
                Arc::ptr_eq(&a.section, &b.section) && a.index.checked_add(n) == Some(b.index)
            }
            (None, None) => true,
            _ => false,
        }
}

#[cfg(test)]
pub(super) static TEST_BATCHED_RUNS: AtomicU64 = AtomicU64::new(0);

fn run(physical: &mut Physical, ops: &[Op], mode: Mode) -> bool {
    if mode == Mode::Empty {
        return true;
    }
    let base = ops[0].at;
    let len = ops.len() * PAGE;
    if mode != Mode::Open {
        victory_gpu::title_memory_unmapping(base, len);
    }
    let Some(first) = &ops[0].slice else {
        let Some(gone) = victory_gpu::um::lazy::unbind(base, len) else {
            return false;
        };
        for op in ops {
            physical.views.remove(&op.at);
        }
        return gone;
    };
    first.section.settle(base);
    match victory_gpu::um::lazy::bind(first.section.um, (first.index * PAGE) as u64, len, base) {
        Some(true) => {}
        _ => return false,
    }
    for op in ops {
        let s = op.slice.as_ref().unwrap();
        physical.views.insert(op.at, s.clone());
    }
    victory_gpu::title_memory_remapped(base, len);
    static BATCH_VIEWS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if ops.len() > 1 && *BATCH_VIEWS.get_or_init(|| {
        std::env::var("VICTORY_BATCH_MAPPING_VIEWS").as_deref() == Ok("1")
    }) {
        #[cfg(test)]
        TEST_BATCHED_RUNS.fetch_add(1, Ordering::Relaxed);
        victory_gpu::title_memory_page_run(
            base, ops.len(), first.section.handle as usize, (first.index * PAGE) as u64,
        );
    } else {
        for op in ops {
            let s = op.slice.as_ref().unwrap();
            victory_gpu::title_memory_view(
                op.at,
                PAGE,
                s.section.handle as usize,
                (s.index * PAGE) as u64,
            );
        }
    }
    static CALLS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    let pages = CALLS[0].fetch_add(ops.len() as u64, Ordering::Relaxed) + ops.len() as u64;
    if mode == Mode::Replace {
        CALLS[2].fetch_add(ops.len() as u64, Ordering::Relaxed);
    }
    let runs = CALLS[1].fetch_add(1, Ordering::Relaxed) + 1;
    if runs.is_power_of_two() {
        tracing::info!(
            pages,
            runs,
            replacements = CALLS[2].load(Ordering::Relaxed),
            "lazy page binding runs"
        );
    }
    true
}

pub(super) fn apply(physical: &mut Physical, ops: Vec<Op>) -> bool {
    let mut ops = ops.into_iter().peekable();
    let mut ok = true;
    while let Some(first) = ops.next() {
        let kind = mode(physical, &first);
        let mut group = vec![first];
        while ops
            .peek()
            .is_some_and(|p| mode(physical, p) == kind && compatible(&group[0], p, group.len()))
        {
            group.push(ops.next().unwrap());
        }
        if !run(physical, &group, kind) {
            tracing::warn!(
                at = format_args!("{:#x}", group[0].at),
                pages = group.len(),
                "the driver did not map pages in the table"
            );
            ok = false;
        }
    }
    ok
}
