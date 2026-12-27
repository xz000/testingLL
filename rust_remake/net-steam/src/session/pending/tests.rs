use super::*;

fn id(n: u64) -> LobbyId {
    LobbyId::from_raw(n)
}

fn expired(result: Option<io::Result<Vec<LobbyId>>>) -> bool {
    matches!(result, Some(Err(e)) if e.kind() == io::ErrorKind::TimedOut)
}

#[test]
fn list_uses_elapsed_time_even_at_high_refresh() {
    let start = Instant::now();
    for hz in [30, 60, 120, 144, 240, 1000] {
        for seconds in [1, 3, 5, 20] {
            let search = Search::new(start + budget(20 * 60));
            for i in 0..hz * seconds {
                let now = start + Duration::from_secs(i) / hz as u32;
                assert!(
                    search.poll(now).is_none(),
                    "{hz} updates/sec after {i} polls"
                );
            }
            search.callback()(Ok(vec![id(11)]));
            assert_eq!(
                search
                    .poll(start + Duration::from_secs(seconds))
                    .unwrap()
                    .unwrap(),
                [id(11)]
            );
        }
    }
}

#[test]
fn reentering_a_list_only_reuses_a_still_running_search() {
    let now = Instant::now();
    let end = now + budget(1200);
    let list = Search::new(end);
    assert!(list.in_flight(now));
    assert!(!list.in_flight(end));
    list.callback()(Ok(vec![id(11)]));
    assert!(!list.in_flight(now));
    assert_eq!(list.poll(end).unwrap().unwrap(), [id(11)]);
}

#[test]
fn list_timeout_does_not_need_a_minimum_number_of_polls() {
    let now = Instant::now();
    let end = now + budget(20 * 60);
    let search = Search::new(end);
    assert!(search.poll(end - Duration::from_nanos(1)).is_none());
    assert!(expired(search.poll(end)));
    assert!(expired(Search::new(end).poll(end + Duration::from_secs(1))));
}

#[test]
fn list_keeps_empty_success_distinct_from_failure_and_from_stale_result() {
    let now = Instant::now();
    let old = Search::new(now);
    let late = old.callback();
    drop(old);
    let new = Search::new(now + Duration::from_secs(20));
    late(Ok(vec![id(11)]));
    assert!(new.poll(now).is_none());
    new.callback()(Ok(vec![]));
    assert!(new.poll(now).unwrap().unwrap().is_empty());
    let failed = Search::new(now);
    failed.callback()(Err(io::Error::other("IOFailure")));
    assert_eq!(
        failed.poll(now).unwrap().unwrap_err().to_string(),
        "IOFailure"
    );
}

fn joining(now: Instant, retries: u32) -> Pending {
    let timeout = budget(300);
    Pending {
        op: Operation::Join {
            id: id(11),
            retries,
        },
        deadline: now + timeout,
        timeout,
    }
}

#[test]
fn completed_create_or_join_wins_over_timeout_and_retry() {
    let now = Instant::now();
    for (op, target) in [
        (Operation::Create, None),
        (
            Operation::Join {
                id: id(11),
                retries: 2,
            },
            Some(id(11)),
        ),
        (
            Operation::Join {
                id: id(11),
                retries: 0,
            },
            Some(id(11)),
        ),
    ] {
        let admissions = Admissions::default();
        let mut pending = Pending {
            op,
            ..joining(now, 0)
        };
        let reply = admissions.start(target);
        for _ in 0..2000 {
            assert!(matches!(pending.poll(now, &admissions), Step::Wait));
        }
        reply(Ok(id(11)));
        assert!(
            matches!(pending.poll(pending.deadline, &admissions), Step::Done(Ok(room)) if room == id(11))
        );
        assert!(admissions.take_result().is_none());
        admissions.drain(|_| panic!("left accepted room"));
    }
}

#[test]
fn explicit_rejection_is_never_retried() {
    let now = Instant::now();
    let mut pending = joining(now, 2);
    let admissions = Admissions::default();
    admissions.start(Some(id(11)))(Err(io::Error::other("rejected")));
    assert!(
        matches!(pending.poll(pending.deadline, &admissions), Step::Done(Err(e)) if e.to_string()=="rejected")
    );
}

#[test]
fn unresponsive_join_has_three_independent_five_second_windows() {
    let now = Instant::now();
    let mut pending = joining(now, 2);
    let admissions = Admissions::default();
    for seconds in [5, 10, 15] {
        let _no_reply = admissions.start(Some(id(11)));
        let end = now + Duration::from_secs(seconds);
        assert!(matches!(
            pending.poll(end - Duration::from_millis(1), &admissions),
            Step::Wait
        ));
        let step = pending.poll(end, &admissions);
        if seconds < 15 {
            assert!(matches!(step, Step::Retry(target) if target == id(11)));
        } else {
            assert!(matches!(step, Step::Done(Err(e)) if e.kind() == io::ErrorKind::TimedOut));
        }
    }
}

fn drained(admissions: &Admissions) -> Vec<LobbyId> {
    let mut left = vec![];
    admissions.drain(|lobby| left.push(lobby));
    left
}

#[test]
fn cancel_after_callback_releases_join_or_creation_exactly_once() {
    for target in [None, Some(id(11))] {
        let admissions = Admissions::default();
        admissions.start(target)(Ok(id(11)));
        admissions.cancel();
        assert_eq!(drained(&admissions), [id(11)]);
        assert!(drained(&admissions).is_empty());
        assert!(admissions.take_result().is_none());
    }
}

#[test]
fn late_success_after_cancel_leaves_only_the_abandoned_room() {
    for target in [None, Some(id(11))] {
        let admissions = Admissions::default();
        let old = admissions.start(target);
        admissions.cancel();
        let new = admissions.start(Some(id(22)));
        new(Ok(id(22)));
        assert_eq!(admissions.take_result().unwrap().unwrap(), id(22));
        old(Ok(id(11)));
        assert_eq!(drained(&admissions), [id(11)]);
        assert!(admissions.take_result().is_none());
    }
}

#[test]
fn immediate_same_room_rejoin_survives_either_callback_order() {
    for old_first in [true, false] {
        let admissions = Admissions::default();
        let old = admissions.start(Some(id(11)));
        admissions.cancel();
        let new = admissions.start(Some(id(11)));
        if old_first {
            old(Ok(id(11)));
            assert!(admissions.take_result().is_none());
            assert!(drained(&admissions).is_empty());
            new(Ok(id(11)));
            assert_eq!(admissions.take_result().unwrap().unwrap(), id(11));
        } else {
            new(Ok(id(11)));
            assert_eq!(admissions.take_result().unwrap().unwrap(), id(11));
            old(Ok(id(11)));
        }
        assert!(drained(&admissions).is_empty());
    }
}

#[test]
fn old_join_success_is_released_if_the_retry_fails_or_is_cancelled() {
    for cancel in [true, false] {
        let admissions = Admissions::default();
        let mut pending = joining(Instant::now(), 1);
        let old = admissions.start(Some(id(11)));
        assert!(matches!(
            pending.poll(pending.deadline, &admissions),
            Step::Retry(_)
        ));
        let retry = admissions.start(Some(id(11)));
        old(Ok(id(11)));
        assert!(drained(&admissions).is_empty());
        if cancel {
            admissions.cancel();
        } else {
            retry(Err(io::Error::other("rejected")));
            assert!(matches!(
                pending.poll(pending.deadline, &admissions),
                Step::Done(Err(_))
            ));
        }
        assert_eq!(drained(&admissions), [id(11)]);
        assert!(drained(&admissions).is_empty());
    }
}

#[test]
fn stale_rejection_and_duplicate_late_successes_do_not_escape() {
    let admissions = Admissions::default();
    let first = admissions.start(Some(id(11)));
    let second = admissions.start(Some(id(11)));
    let third = admissions.start(Some(id(11)));
    admissions.cancel();
    first(Ok(id(11)));
    second(Err(io::Error::other("old")));
    third(Ok(id(11)));
    assert_eq!(drained(&admissions), [id(11)]);
    assert!(admissions.take_result().is_none());
}

#[test]
fn relinquished_room_is_no_longer_protected_from_late_success() {
    let admissions = Admissions::default();
    let first = admissions.start(Some(id(11)));
    admissions.start(Some(id(11)))(Ok(id(11)));
    assert_eq!(admissions.take_result().unwrap().unwrap(), id(11));
    admissions.left();
    first(Ok(id(11)));
    assert_eq!(drained(&admissions), [id(11)]);
}
