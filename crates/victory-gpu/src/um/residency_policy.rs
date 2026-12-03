//! Portable migration planning shared by the residency worker and benchmarks.

pub(super) const RUN: usize = 16;

pub(super) fn next_budget(pages: usize, maximum: usize, move_us: u64, interval_us: u64) -> usize {
    let minimum = RUN.min(maximum);
    if move_us > 2_000 || move_us > 500 && interval_us > 50_000 {
        (pages / 2).max(minimum)
    } else if move_us < 1_000 && (1..=40_000).contains(&interval_us) {
        (pages + (pages / 8).max(1)).min(maximum)
    } else {
        pages
    }
}

#[derive(Clone, Copy)]
pub(super) struct Move {
    pub(super) id: usize,
    pub(super) index: usize,
    pub(super) weight: u8,
}

pub(super) fn runs(mut moves: Vec<Move>, most: usize) -> Vec<(usize, usize, usize)> {
    if most == 0 {
        return Vec::new();
    }
    if moves.len() > most {
        moves.sort_unstable_by_key(|page| std::cmp::Reverse(page.weight));
        moves.truncate(most);
    }
    moves.sort_unstable_by_key(|m| (m.id, m.index));
    let mut runs: Vec<(usize, usize, usize)> = Vec::new();
    for m in moves {
        match runs.last_mut() {
            Some((id, first, n)) if *id == m.id && *first + *n == m.index && *n < RUN => *n += 1,
            _ => runs.push((m.id, m.index, 1)),
        }
    }
    runs
}
