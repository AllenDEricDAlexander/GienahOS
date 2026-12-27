//! A task is ready at most once. Store two byte indices per slot, rather
//! than reserving MAX_TASKS indices for each priority. Each nonempty list
//! is circular so removing the head or tail takes the same constant time.
use crate::config::{MAX_PRIORITIES, MAX_TASKS};
use crate::Priority;

const EMPTY: u8 = u8::MAX;
const _: () = assert!(MAX_TASKS <= 32 && MAX_PRIORITIES <= 32);

pub(super) struct ReadyQueues {
    heads: [u8; MAX_PRIORITIES],
    next: [u8; MAX_TASKS],
    prev: [u8; MAX_TASKS],
    bitmap: u32,
}

impl ReadyQueues {
    pub const fn new() -> Self {
        Self {
            heads: [EMPTY; MAX_PRIORITIES],
            next: [EMPTY; MAX_TASKS],
            prev: [EMPTY; MAX_TASKS],
            bitmap: 0,
        }
    }

    pub fn highest(&self) -> Option<Priority> {
        if self.bitmap == 0 {
            None
        } else {
            Some((31 - self.bitmap.leading_zeros()) as Priority)
        }
    }

    pub fn has_peers(&self, priority: Priority) -> bool {
        self.heads[priority as usize] != EMPTY
    }

    pub fn push(&mut self, slot: u8, priority: Priority) {
        let i = slot as usize;
        debug_assert_eq!(self.next[i], EMPTY);
        let head = &mut self.heads[priority as usize];
        if *head == EMPTY {
            *head = slot;
            self.prev[i] = slot;
            self.next[i] = slot;
            self.bitmap |= 1 << priority;
        } else {
            let tail = self.prev[*head as usize];
            self.next[tail as usize] = slot;
            self.prev[i] = tail;
            self.next[i] = *head;
            self.prev[*head as usize] = slot;
        }
    }

    pub fn remove(&mut self, slot: u8, priority: Priority) {
        let i = slot as usize;
        let head = &mut self.heads[priority as usize];
        let next = self.next[i];
        let prev = self.prev[i];
        debug_assert_ne!(next, EMPTY);
        if next == slot {
            debug_assert_eq!(*head, slot);
            *head = EMPTY;
            self.bitmap &= !(1 << priority);
        } else {
            self.next[prev as usize] = next;
            self.prev[next as usize] = prev;
            if *head == slot {
                *head = next;
            }
        }
        self.next[i] = EMPTY;
        self.prev[i] = EMPTY;
    }

    pub fn pop(&mut self) -> Option<u8> {
        let priority = self.highest()?;
        let slot = self.heads[priority as usize];
        self.remove(slot, priority);
        Some(slot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn priority_changes_removals_and_rotations_match_fifo_reference() {
        let mut q = ReadyQueues::new();
        let mut reference = VecDeque::new();
        let mut random = 735u32;
        for step in 0..10000 {
            random = random.wrapping_mul(1664525).wrapping_add(1013904223);
            let slot = ((random >> 16) as usize % MAX_TASKS) as u8;
            let priority = ((random >> 8) as usize % MAX_PRIORITIES) as u8;
            if let Some(index) = reference.iter().position(|&(s, _)| s == slot) {
                let (_, old) = reference.remove(index).unwrap();
                q.remove(slot, old);
            }
            q.push(slot, priority);
            reference.push_back((slot, priority));
            let highest = reference.iter().map(|&(_, p)| p).max();
            assert_eq!(q.highest(), highest);
            if step % 3 == 0 {
                let pos = reference
                    .iter()
                    .position(|&(_, p)| Some(p) == highest)
                    .unwrap();
                assert_eq!(q.pop(), Some(reference.remove(pos).unwrap().0));
            }
        }
        while let Some((s, p)) = reference.pop_front() {
            q.remove(s, p);
        }
        for slot in 0..MAX_TASKS as u8 {
            q.push(slot, 4);
        }
        for slot in 0..MAX_TASKS as u8 {
            assert_eq!(q.pop(), Some(slot));
        }
        assert_eq!(q.pop(), None);
        assert!(core::mem::size_of::<ReadyQueues>() <= 8 + MAX_PRIORITIES + 2 * MAX_TASKS);
    }
}
