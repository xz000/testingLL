//! Compare post-frame Worlds. A missing sample says nothing about desync.
//! This observer cannot install snapshots, request frames or change inputs.
use super::*;
use std::collections::VecDeque;

const WINDOW: usize = 32;

struct Sample {
    seq: u64,
    phase: InputPhase,
    hash: u64,
}

pub(super) struct Checks {
    pub(super) match_id: u64,
    waiting: VecDeque<Sample>,
    reported: bool,
}

impl Checks {
    pub(super) fn new(opening: &[u8]) -> Self {
        // Only called with a committed opening. Never accept an unscoped sample.
        Self {
            match_id: Opening::decode(opening).map_or(0, |o| o.match_id),
            waiting: VecDeque::new(),
            reported: false,
        }
    }

    pub(super) fn reset(&mut self) {
        self.waiting.clear();
        self.reported = false;
    }

    pub(super) fn pending(&self) -> bool {
        !self.waiting.is_empty()
    }

    pub(super) fn after_frame<T: Transport>(
        &mut self,
        host: Option<&mut HostLockstep<T>>,
        world: &World,
        seq: u64,
        phase: InputPhase,
        boundary: bool,
    ) -> Option<u64> {
        // Absolute sequence, including shopping and transition ticks. Local
        // frame counts differ after promotion, catch-up or rejoining.
        if self.match_id == 0
            || (!boundary && seq % crate::SNAPSHOT_EVERY != crate::SNAPSHOT_EVERY - 1)
        {
            return None;
        }
        let hash = game_core::world_ser::state_hash(world);
        if let Some(host) = host {
            host.broadcast_match_hash(self.match_id, seq, hash);
        } else {
            // A single lost hash must also expire when every later one matches.
            while self
                .waiting
                .front()
                .is_some_and(|s| seq.saturating_sub(s.seq) >= WINDOW as u64 * crate::SNAPSHOT_EVERY)
            {
                self.waiting.pop_front();
            }
            if self.waiting.len() >= WINDOW {
                self.waiting.pop_front();
            }
            self.waiting.push_back(Sample { seq, phase, hash });
        }
        Some(hash)
    }

    /// The network inbox holds early host samples. This queue holds local
    /// samples until the host hash arrives, including when play is paused.
    pub(super) fn compare<T: Transport>(
        &mut self,
        cli: &mut ClientLockstep<T>,
        trace: bool,
    ) -> bool {
        let id = self.match_id;
        let mut mismatch = false;
        let mut reported = self.reported;
        self.waiting.retain(|sample| {
            let Sample { seq, phase, hash } = *sample;
            let Some(remote) = cli.take_match_hash(id, seq) else {
                return true;
            };
            let same = hash == remote;
            if !same {
                mismatch = true;
                if !reported {
                    logging::log(&format!(
                        "[unified] DESYNC match={id} seq={seq} phase={phase:?} owner={:?} host={remote:016x} local={hash:016x}",
                        cli.host_peer()
                    ));
                    reported = true;
                }
            }
            if trace {
                logging::log(&format!(
                    "[unified-check] match={id} seq={seq} host={remote:016x} local={hash:016x} equal={same}"
                ));
            }
            false
        });
        self.reported = reported;
        mismatch
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::setup_nodes;
    use super::*;
    use crate::steam::test_wire::MemoryTransport;
    use game_core::world_ser::state_hash;

    #[test]
    fn late_hash_warns_without_rewriting_world_or_interrupting_the_next_input_frame() {
        let (mut host, [mut b, mut c], [a, bs, cs]) = setup_nodes();
        let (mut ar, mut aw, mut am, _, _) = Running::from_start(a);
        let (mut br, mut bw, mut bm, _, _) = Running::from_start(bs);
        let (mut cr, mut cw, mut cm, _, _) = Running::from_start(cs);
        let mut mismatches = Vec::new();
        for seq in 1..=511 {
            let before = ar.clock.input_phase(&am);
            let (sent, frame) = host.try_emit().unwrap();
            assert_eq!(sent, seq);
            ar.apply(&mut aw, &mut am, 0, seq, &frame).unwrap();
            let after = ar.clock.input_phase(&am);
            host.set_unified_input_phase(after);

            // B consumes the frame before the hash has even been sent.
            assert_eq!(b.step_frame(&mut br.buf).unwrap().unwrap(), frame);
            br.apply(&mut bw, &mut bm, 1, seq, &frame).unwrap();
            if seq == 509 {
                assert_eq!(before, InputPhase::Battle(1));
                bw.players[1].hp -= crate::Fix64::from_num(1);
            }
            br.checks
                .after_frame::<MemoryTransport>(None, &bw, seq, before, before != after);
            assert!(!br.checks.compare(&mut b, false));
            let sent_hash =
                ar.checks
                    .after_frame(Some(&mut host), &aw, seq, before, before != after);
            assert_eq!(sent_hash.is_some(), seq % 30 == 29 || before != after);

            // C receives both together. There must be no client acknowledgement.
            assert_eq!(c.step_frame(&mut cr.buf).unwrap().unwrap(), frame);
            cr.apply(&mut cw, &mut cm, 2, seq, &frame).unwrap();
            cr.checks
                .after_frame::<MemoryTransport>(None, &cw, seq, before, before != after);
            assert!(!cr.checks.compare(&mut c, false));
            assert!(!cr.checks.pending());
            assert_eq!(state_hash(&cw), state_hash(&aw));

            let local = br.clock.capture(&bw, &bm);
            assert!(!b.pump_learning(&mut br.buf).unwrap());
            if br.checks.compare(&mut b, false) {
                mismatches.push(seq);
            }
            assert!(local == br.clock.capture(&bw, &bm));
            assert!(!br.checks.pending());
            assert_eq!(b.expect_seq(), seq + 1);
            assert_eq!(host.next_seq(), seq + 1);
            assert!(host
                .transport_ref()
                .mail
                .borrow()
                .get(&host.transport_ref().peer)
                .is_none_or(|inbox| inbox.is_empty()));
        }
        assert_eq!(mismatches, [509]);
        assert!(br.checks.reported);
        assert_ne!(state_hash(&bw), state_hash(&aw));
        assert_eq!(b.frame_requests_sent(), 0);
    }

    #[test]
    fn missing_wrong_match_and_reset_are_not_divergence() {
        let (mut host, [mut b, _], [_, bs, _]) = setup_nodes();
        let (mut run, world, _, _, _) = Running::from_start(bs);
        let checks = &mut run.checks;
        let id = checks.match_id;
        let sample = |c: &mut Checks, seq| {
            c.after_frame::<MemoryTransport>(None, &world, seq, InputPhase::Battle(1), false)
                .unwrap()
        };
        let hash = sample(checks, 29);
        host.broadcast_match_hash(id + 1, 29, !hash);
        b.pump_learning(&mut run.buf).unwrap();
        assert!(!checks.compare(&mut b, false));
        assert!(checks.pending());
        for n in 1..=WINDOW as u64 {
            let seq = n * 30 + 29;
            sample(checks, seq);
            host.broadcast_match_hash(id, seq, hash);
            b.pump_learning(&mut run.buf).unwrap();
            assert!(!checks.compare(&mut b, false));
        }
        assert!(!checks.pending());
        for n in 33..100 {
            sample(checks, n * 30 + 29);
        }
        assert_eq!(checks.waiting.len(), WINDOW);
        checks.reset();
        assert!(!checks.pending());
        assert!(!checks.reported);
    }

    #[test]
    fn terminal_or_paused_sample_can_match_without_a_successor_frame() {
        let (mut host, [mut b, _], [_, bs, _]) = setup_nodes();
        let (mut run, world, _, _, _) = Running::from_start(bs);
        let checks = &mut run.checks;
        let hash = checks
            .after_frame::<MemoryTransport>(None, &world, 12, InputPhase::Battle(1), true)
            .unwrap();
        assert!(!checks.compare(&mut b, false));
        host.broadcast_match_hash(checks.match_id, 12, !hash);
        b.pump_learning(&mut run.buf).unwrap();
        assert!(checks.compare(&mut b, false));
        assert!(!checks.compare(&mut b, false));
        assert!(!checks.pending());
    }
}
