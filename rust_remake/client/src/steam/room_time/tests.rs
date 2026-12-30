use super::*;

fn s(n: u64) -> Duration {
    Duration::from_secs(n)
}

#[test]
fn deadlines_are_independent_of_update_rate() {
    for hz in [30u32, 60, 120, 144, 240, 360, 1000] {
        let epoch = s(4321);
        let mut join = RoomClock::enter(epoch);
        let mut live = RoomClock::enter(epoch);
        live.heard(epoch);
        for i in 0..=150 * hz {
            let now = epoch + s(i.into()) / hz;
            assert_eq!(join.begin_wait_if_silent(now), i == 30 * hz);
            assert_eq!(live.begin_wait_if_silent(now), i == 4 * hz);
            assert_eq!(live.opening_timed_out(now), i >= 4 * hz);
            assert_eq!(live.remaining(now).is_zero(), i >= 124 * hz);
            assert_eq!(join.remaining(now).is_zero(), i == 150 * hz);
        }
    }
}

#[test]
fn heartbeat_at_deadline_wins_and_same_owner_can_resume() {
    let mut clock = RoomClock::enter(s(9));
    clock.heard(s(39));
    assert!(!clock.begin_wait_if_silent(s(39)));
    clock.heard(s(43));
    assert!(!clock.begin_wait_if_silent(s(43)));
    assert!(clock.begin_wait_if_silent(s(47)));
    assert_eq!(clock.waited(s(49)), s(2));
    clock.heard(s(49));
    assert!(!clock.waiting());
    assert!(clock.begin_wait_if_silent(s(53)));
    let mut replacement = RoomClock::enter(s(54));
    assert!(!replacement.begin_wait_if_silent(s(83)));
    assert!(replacement.begin_wait_if_silent(s(84)));
}

#[test]
fn late_match_publication_preempts_election_and_cannot_extend_its_deadline() {
    let mut clock = RoomClock::enter(s(1));
    clock.heard(s(5));
    assert!(clock.begin_wait_if_silent(s(9)));
    clock.note_match(s(10));
    assert!(!clock.waiting());
    clock.heard(s(12));
    clock.note_match(s(13));
    assert!(!clock.opening_timed_out(s(13)));
    assert!(clock.opening_timed_out(s(14)));
    assert!(!clock.begin_wait_if_silent(s(17)));
    let mut fresh = RoomClock::enter(s(17));
    assert!(!fresh.awaiting_opening());
    fresh.heard(s(19));
    assert!(fresh.begin_wait_if_silent(s(23)));
}

#[test]
fn membership_requires_four_spaced_consecutive_absences() {
    let mut c = RoomClock::enter(s(1));
    assert!(!c.removed(s(1), || panic!("too early")));
    assert!(!c.removed(s(50), || true));
    for _ in 0..500 {
        assert!(!c.removed(s(50), || panic!("catch-up")));
    }
    assert!(!c.removed(s(50) + HALF_SECOND, || true));
    assert!(!c.removed(s(51), || false));
    for i in 1..=4 {
        assert_eq!(c.removed(s(51) + HALF_SECOND * i, || true), i == 4);
    }
}

#[test]
fn roster_handoff_and_logs_have_independent_clocks() {
    let mut c = RoomClock::enter(s(200));
    for i in 0..=2000 {
        let now = s(200) + Duration::from_millis(i);
        assert_eq!(c.roster_due(now), i % 500 == 0);
        assert_eq!(c.handoff_due(now), i % 500 == 0);
        assert_eq!(c.log_due(now), i % 2000 == 0);
    }
}

#[test]
fn rejoin_response_and_timeout_use_elapsed_time_and_current_target() {
    let mut p = RejoinProbe::default();
    assert_eq!(p.poll(s(2), Some(7), &[]), Probe::Idle);
    assert_eq!(p.poll(s(3), Some(7), &[(7, false)]), Probe::Query(7));
    for i in 0..3000 {
        assert_eq!(
            p.poll(s(3) + Duration::from_millis(i), Some(7), &[(8, false)]),
            Probe::Idle
        );
    }
    assert_eq!(p.poll(s(6), Some(7), &[(7, true)]), Probe::Reply(7, true));
    assert_eq!(p.poll(s(15), Some(7), &[]), Probe::Idle);
    assert_eq!(p.poll(s(16), Some(7), &[]), Probe::Query(7));
    assert_eq!(p.poll(s(17), Some(8), &[(7, false)]), Probe::Query(8));
    assert_eq!(p.poll(s(20), Some(8), &[]), Probe::TimedOut);
    assert_eq!(p.poll(s(21), Some(8), &[(8, false)]), Probe::Idle);
    assert_eq!(p.poll(s(30), Some(8), &[]), Probe::Query(8));
    p.cooldown(s(30));
    assert_eq!(p.poll(s(39), Some(8), &[]), Probe::Idle);
    assert_eq!(p.poll(s(40), Some(8), &[]), Probe::Query(8));
    assert_eq!(p.poll(s(41), None, &[(8, false)]), Probe::Idle);
}
