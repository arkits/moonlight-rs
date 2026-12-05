//! Loss recovery through long-term references (LTR), for encoders whose API is
//! "mark this frame as LTR slot k" and "predict this frame only from LTR slot k"
//! (AMF and Quick Sync; VideoToolbox and NVENC have their own schemes).
//!
//! Every `interval` frames the current frame is marked into a slot (the free one,
//! else the oldest). When the client reports frames `start..` lost, every slot
//! holding a frame from `start` on is dropped — those frames were built on what
//! the client lost — and the next frame predicts from the newest slot left: a
//! P-frame instead of a keyframe. With no slot left it is a keyframe after all.

use super::encoder::Request;

/// What to do with the next frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Plan {
    /// Encode a keyframe.
    pub idr: bool,
    /// Mark this frame as long-term reference `slot`.
    pub mark: Option<usize>,
    /// Predict this frame only from long-term reference `slot` (a recovery frame).
    pub reference: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct Ltr {
    /// Protocol frame index held in each slot.
    slots: Vec<Option<u32>>,
    interval: u32,
    last_mark: Option<u32>,
}

impl Ltr {
    /// `slots` long-term references (at least one), refreshed every `interval` frames.
    pub fn new(slots: usize, interval: u32) -> Self {
        Self { slots: vec![None; slots.max(1)], interval: interval.max(1), last_mark: None }
    }

    /// The usual cadence: a slot refreshed four times a second.
    pub fn for_fps(slots: usize, fps: u32) -> Self {
        Self::new(slots, fps / 4)
    }

    pub fn slots(&self) -> usize {
        self.slots.len()
    }

    /// The frame held in `slot`.
    pub fn slot(&self, slot: usize) -> Option<u32> {
        self.slots.get(slot).copied().flatten()
    }

    /// Decide how to encode frame `index` given the client's request.
    pub fn plan(&mut self, index: u32, req: Request) -> Plan {
        let mut plan = Plan::default();
        match req {
            Request::None => {}
            Request::Idr => plan.idr = true,
            Request::Invalidate { start, .. } => {
                for s in &mut self.slots {
                    if s.is_some_and(|i| i >= start) {
                        *s = None;
                    }
                }
                let newest = self.slots.iter().enumerate().filter_map(|(k, s)| s.map(|i| (i, k))).max();
                match newest {
                    Some((_, k)) => plan.reference = Some(k),
                    None => plan.idr = true,
                }
            }
        }
        if plan.idr {
            self.slots.fill(None);
            plan.reference = None;
            self.last_mark = None;
        }
        let due = self.last_mark.is_none_or(|m| index.wrapping_sub(m) >= self.interval);
        if due {
            // A free slot, else the oldest; never the one this frame predicts from.
            let slot = (0..self.slots.len())
                .filter(|&k| Some(k) != plan.reference)
                .min_by_key(|&k| self.slots[k].map_or((0, 0), |i| (1, i)));
            if let Some(k) = slot {
                self.slots[k] = Some(index);
                self.last_mark = Some(index);
                plan.mark = Some(k);
            }
        }
        plan
    }

    /// The encoder produced a keyframe on its own: earlier references are gone.
    pub fn keyframe(&mut self, index: u32) {
        for s in &mut self.slots {
            if s.is_some_and(|i| i != index) {
                *s = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(ltr: &mut Ltr, frames: std::ops::Range<u32>) -> Vec<Plan> {
        frames.map(|i| ltr.plan(i, Request::None)).collect()
    }

    #[test]
    fn marks_on_the_first_frame_and_every_interval() {
        let mut ltr = Ltr::new(2, 4);
        let plans = run(&mut ltr, 0..13);
        let marks: Vec<(usize, usize)> = plans.iter().enumerate().filter_map(|(i, p)| p.mark.map(|k| (i, k))).collect();
        // Slots alternate: free first, then the oldest.
        assert_eq!(marks, vec![(0, 0), (4, 1), (8, 0), (12, 1)]);
        assert!(plans.iter().all(|p| !p.idr && p.reference.is_none()));
    }

    #[test]
    fn recovers_from_the_newest_reference_before_the_loss() {
        let mut ltr = Ltr::new(2, 4);
        run(&mut ltr, 0..10); // slot 0 = frame 8, slot 1 = frame 4
        // Frames 9.. lost: frame 8 is still good.
        let p = ltr.plan(10, Request::Invalidate { start: 9, end: 9 });
        assert_eq!(p, Plan { idr: false, mark: None, reference: Some(0) });
        // Frames 6.. lost: frame 8 was built on them; fall back to frame 4.
        let mut ltr = Ltr::new(2, 4);
        run(&mut ltr, 0..10);
        let p = ltr.plan(10, Request::Invalidate { start: 6, end: 7 });
        assert_eq!(p.reference, Some(1));
        assert!(!p.idr);
        // The dropped slot is free again and taken at the next mark.
        assert_eq!(ltr.plan(11, Request::None).mark, None);
        assert_eq!(ltr.plan(14, Request::None).mark, Some(0));
    }

    #[test]
    fn keyframe_when_nothing_old_enough_is_left() {
        let mut ltr = Ltr::new(2, 4);
        run(&mut ltr, 0..6); // slots: 0, 4
        let p = ltr.plan(6, Request::Invalidate { start: 0, end: 5 });
        assert!(p.idr);
        assert_eq!(p.reference, None);
        // The keyframe becomes the first reference again.
        assert_eq!(p.mark, Some(0));
        assert_eq!(ltr.plan(7, Request::Invalidate { start: 7, end: 7 }).reference, Some(0));
    }

    #[test]
    fn never_marks_over_the_reference_in_use() {
        let mut ltr = Ltr::new(1, 1);
        ltr.plan(0, Request::None);
        let p = ltr.plan(1, Request::Invalidate { start: 1, end: 1 });
        assert_eq!(p, Plan { idr: false, mark: None, reference: Some(0) });
        // The next frame takes the slot.
        assert_eq!(ltr.plan(2, Request::None).mark, Some(0));
    }

    #[test]
    fn idr_request_resets_the_slots() {
        let mut ltr = Ltr::new(2, 4);
        run(&mut ltr, 0..9);
        let p = ltr.plan(9, Request::Idr);
        assert_eq!(p, Plan { idr: true, mark: Some(0), reference: None });
        // Only the keyframe is left to recover from.
        assert_eq!(ltr.plan(10, Request::Invalidate { start: 10, end: 10 }).reference, Some(0));
    }

    #[test]
    fn spontaneous_keyframe_drops_older_references() {
        let mut ltr = Ltr::new(2, 4);
        run(&mut ltr, 0..5); // slots: 0, 4
        ltr.keyframe(4);
        assert_eq!(ltr.plan(5, Request::Invalidate { start: 5, end: 5 }).reference, Some(1));
        let mut ltr = Ltr::new(2, 4);
        run(&mut ltr, 0..6);
        ltr.keyframe(5);
        assert!(ltr.plan(6, Request::Invalidate { start: 6, end: 6 }).idr);
    }
}
