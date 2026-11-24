//! Caps on open event streams, per API token and hub-wide.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Most open streams per API token.
pub const MAX_STREAMS_PER_TOKEN: usize = 4;
/// Most open streams hub-wide, sessions included.
pub const MAX_STREAMS: usize = 64;

/// Open-stream counts behind [`MAX_STREAMS_PER_TOKEN`] and [`MAX_STREAMS`].
#[derive(Debug, Default)]
pub struct StreamSlots(Mutex<SlotCounts>);

#[derive(Debug, Default)]
struct SlotCounts {
    total: usize,
    per_token: HashMap<i64, usize>,
}

impl StreamSlots {
    /// Takes a slot for a stream of `token` (`None`: a session), or `None`
    /// when a cap is reached. The slot is given back when the guard drops.
    pub fn acquire(slots: &Arc<StreamSlots>, token: Option<i64>) -> Option<StreamSlot> {
        let mut c = slots.0.lock().unwrap_or_else(|e| e.into_inner());
        let mine = token.map_or(0, |id| c.per_token.get(&id).copied().unwrap_or(0));
        if c.total >= MAX_STREAMS || mine >= MAX_STREAMS_PER_TOKEN {
            return None;
        }
        c.total += 1;
        if let Some(id) = token {
            c.per_token.insert(id, mine + 1);
        }
        Some(StreamSlot {
            slots: slots.clone(),
            token,
        })
    }

    /// Streams open now.
    pub fn open(&self) -> usize {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).total
    }
}

/// One open stream; frees its slot on drop (the client went away or the
/// stream ended).
#[derive(Debug)]
pub struct StreamSlot {
    slots: Arc<StreamSlots>,
    token: Option<i64>,
}

impl Drop for StreamSlot {
    fn drop(&mut self) {
        let mut c = self.slots.0.lock().unwrap_or_else(|e| e.into_inner());
        c.total = c.total.saturating_sub(1);
        if let Some(id) = self.token
            && let Some(n) = c.per_token.get_mut(&id)
        {
            *n = n.saturating_sub(1);
            if *n == 0 {
                c.per_token.remove(&id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_cap_per_token_and_overall() {
        let slots = Arc::new(StreamSlots::default());
        let mine: Vec<_> = (0..MAX_STREAMS_PER_TOKEN)
            .map(|_| StreamSlots::acquire(&slots, Some(1)).unwrap())
            .collect();
        assert!(StreamSlots::acquire(&slots, Some(1)).is_none());
        let other = StreamSlots::acquire(&slots, Some(2)).unwrap();
        drop(mine);
        assert_eq!(slots.open(), 1);
        let _again = StreamSlots::acquire(&slots, Some(1)).unwrap();
        drop(other);
        let rest: Vec<_> = (1..MAX_STREAMS)
            .map(|_| StreamSlots::acquire(&slots, None).unwrap())
            .collect();
        assert_eq!(slots.open(), MAX_STREAMS);
        assert!(StreamSlots::acquire(&slots, None).is_none());
        assert!(StreamSlots::acquire(&slots, Some(3)).is_none());
        drop(rest);
        assert_eq!(slots.open(), 1);
    }
}
