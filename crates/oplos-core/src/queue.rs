use crate::types::{RepeatMode, TrackId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlayQueue {
    items: Vec<TrackId>,
    current: Option<usize>,
    shuffle: bool,
    repeat: RepeatMode,
    shuffle_order: Vec<usize>,
    shuffle_cursor: usize,
    rng_state: u64,
}

impl Default for RepeatMode {
    fn default() -> Self {
        Self::Off
    }
}

impl PlayQueue {
    pub fn new() -> Self {
        Self {
            rng_state: 0x9E37_79B9_7F4A_7C15,
            ..Default::default()
        }
    }

    pub fn items(&self) -> &[TrackId] {
        &self.items
    }

    pub fn current_index(&self) -> Option<usize> {
        self.current
    }

    pub fn current_track(&self) -> Option<TrackId> {
        self.current.and_then(|i| self.items.get(i).copied())
    }

    pub fn shuffle(&self) -> bool {
        self.shuffle
    }

    pub fn repeat(&self) -> RepeatMode {
        self.repeat
    }

    pub fn set_list(&mut self, tracks: Vec<TrackId>, start_index: usize) {
        self.items = tracks;
        if self.items.is_empty() {
            self.current = None;
        } else {
            self.current = Some(start_index.min(self.items.len() - 1));
        }
        self.rebuild_shuffle();
    }

    pub fn enqueue(&mut self, tracks: Vec<TrackId>) {
        let was_empty = self.items.is_empty();
        self.items.extend(tracks);
        if was_empty && !self.items.is_empty() {
            self.current = Some(0);
        }
        self.rebuild_shuffle();
    }

    pub fn play_next(&mut self, tracks: Vec<TrackId>) {
        if tracks.is_empty() {
            return;
        }
        let insert_at = self.current.map(|i| (i + 1).min(self.items.len())).unwrap_or(0);
        for (offset, id) in tracks.into_iter().enumerate() {
            self.items.insert(insert_at + offset, id);
        }
        if self.current.is_none() && !self.items.is_empty() {
            self.current = Some(0);
        }
        self.rebuild_shuffle();
    }

    pub fn remove_at(&mut self, idx: usize) {
        if idx >= self.items.len() {
            return;
        }
        self.items.remove(idx);
        if let Some(cur) = self.current {
            if self.items.is_empty() {
                self.current = None;
            } else if idx < cur {
                self.current = Some(cur - 1);
            } else if idx == cur {
                self.current = Some(cur.min(self.items.len() - 1));
            }
        }
        self.rebuild_shuffle();
    }

    pub fn remove_track_id(&mut self, track_id: TrackId) -> bool {
        let mut removed = false;
        let mut idx = 0;
        while idx < self.items.len() {
            if self.items[idx] == track_id {
                self.remove_at(idx);
                removed = true;
            } else {
                idx += 1;
            }
        }
        removed
    }

    pub fn reorder(&mut self, from: usize, to: usize) {
        if from >= self.items.len() || to >= self.items.len() || from == to {
            return;
        }
        let item = self.items.remove(from);
        self.items.insert(to, item);
        if let Some(cur) = self.current {
            self.current = Some(if cur == from {
                to
            } else if from < cur && cur <= to {
                cur - 1
            } else if to <= cur && cur < from {
                cur + 1
            } else {
                cur
            });
        }
        self.rebuild_shuffle();
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.current = None;
        self.shuffle_order.clear();
        self.shuffle_cursor = 0;
    }

    pub fn set_current_index(&mut self, idx: usize) -> Option<TrackId> {
        if idx < self.items.len() {
            self.current = Some(idx);
            if let Some(pos) = self.shuffle_order.iter().position(|&x| x == idx) {
                self.shuffle_cursor = pos;
            }
            Some(self.items[idx])
        } else {
            None
        }
    }

    pub fn set_shuffle(&mut self, enabled: bool) {
        if self.shuffle != enabled {
            self.shuffle = enabled;
            self.rebuild_shuffle();
        }
    }

    pub fn cycle_repeat(&mut self) -> RepeatMode {
        self.repeat = self.repeat.next();
        self.repeat
    }

    pub fn peek_next(&self) -> Option<usize> {
        if self.items.is_empty() {
            return None;
        }
        if self.repeat == RepeatMode::One {
            return self.current;
        }
        let Some(cur) = self.current else {
            return Some(0);
        };
        if self.shuffle && !self.shuffle_order.is_empty() {
            let next_pos = self.shuffle_cursor + 1;
            if next_pos < self.shuffle_order.len() {
                return Some(self.shuffle_order[next_pos]);
            }
            return if self.repeat == RepeatMode::All {
                self.shuffle_order.first().copied()
            } else {
                None
            };
        }
        if cur + 1 < self.items.len() {
            Some(cur + 1)
        } else if self.repeat == RepeatMode::All {
            Some(0)
        } else {
            None
        }
    }

    pub fn advance_next(&mut self, ignore_repeat_one: bool) -> Option<TrackId> {
        if self.items.is_empty() {
            return None;
        }
        if self.repeat == RepeatMode::One && !ignore_repeat_one {
            return self.current_track();
        }
        let Some(cur) = self.current else {
            self.current = Some(0);
            return self.current_track();
        };
        if self.shuffle && !self.shuffle_order.is_empty() {
            let next_pos = self.shuffle_cursor + 1;
            if next_pos < self.shuffle_order.len() {
                self.shuffle_cursor = next_pos;
                self.current = Some(self.shuffle_order[next_pos]);
                return self.current_track();
            }
            if self.repeat == RepeatMode::All {
                self.rebuild_shuffle();
                self.shuffle_cursor = 0;
                self.current = self.shuffle_order.first().copied();
                return self.current_track();
            }
            return None;
        }
        if cur + 1 < self.items.len() {
            self.current = Some(cur + 1);
            self.current_track()
        } else if self.repeat == RepeatMode::All {
            self.current = Some(0);
            self.current_track()
        } else {
            None
        }
    }

    pub fn step_prev(&mut self) -> Option<TrackId> {
        if self.items.is_empty() {
            return None;
        }
        let Some(cur) = self.current else {
            self.current = Some(0);
            return self.current_track();
        };
        if self.shuffle && !self.shuffle_order.is_empty() {
            if self.shuffle_cursor > 0 {
                self.shuffle_cursor -= 1;
                self.current = Some(self.shuffle_order[self.shuffle_cursor]);
            }
            return self.current_track();
        }
        if cur > 0 {
            self.current = Some(cur - 1);
        } else if self.repeat == RepeatMode::All {
            self.current = Some(self.items.len() - 1);
        }
        self.current_track()
    }

    fn next_rand(&mut self) -> usize {
        // xorshift64*
        let mut x = self.rng_state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng_state = x;
        (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as usize
    }

    fn rebuild_shuffle(&mut self) {
        self.shuffle_order.clear();
        self.shuffle_cursor = 0;
        if !self.shuffle || self.items.is_empty() {
            return;
        }
        let mut indices: Vec<usize> = (0..self.items.len()).collect();
        for i in (1..indices.len()).rev() {
            let j = self.next_rand() % (i + 1);
            indices.swap(i, j);
        }
        if let Some(cur) = self.current {
            if let Some(pos) = indices.iter().position(|&x| x == cur) {
                indices.swap(0, pos);
            }
        }
        self.shuffle_order = indices;
        self.shuffle_cursor = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_play_next_reorder_and_repeat() {
        let mut q = PlayQueue::new();
        q.set_list(vec![10, 20, 30], 0);
        assert_eq!(q.current_track(), Some(10));
        q.play_next(vec![99]);
        assert_eq!(q.items(), &[10, 99, 20, 30]);
        q.reorder(3, 1);
        assert_eq!(q.items(), &[10, 30, 99, 20]);
        assert_eq!(q.advance_next(false), Some(30));
        assert_eq!(q.cycle_repeat(), RepeatMode::All);
        q.set_current_index(3);
        assert_eq!(q.advance_next(false), Some(10));
        assert!(q.remove_track_id(30));
        assert_eq!(q.items(), &[10, 99, 20]);
        assert!(!q.remove_track_id(999));
    }
}
