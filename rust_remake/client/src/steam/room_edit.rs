//! Only the current room's host gets a draft. Viewers always read the live lobby data.
use crate::settings_ui::RoomMeta;
use game_core::meta::MatchConfig;

/// Ownership transfer must not turn the number currently present into the
/// room's start threshold. Use the Steam limit, even when not all seats are full.
pub(crate) fn room_capacity(limit: u32, present: usize) -> usize {
    (limit as usize).max(present).clamp(2, crate::STEAM_MAX_PLAYERS as usize)
}

/// Local full/host countdown or the underfull host's manual countdown at a client.
pub(crate) fn countdown_locked(active: bool, remaining: f32, manual_ms: u16) -> bool {
    let limit = crate::STEAM_COUNTDOWN_LOCK_SECS;
    (active && remaining <= limit) || (manual_ms > 0 && f32::from(manual_ms) / 1000.0 <= limit)
}

/// Only the UI is locked in the last two seconds. A unified host can still
/// cancel the opening, e.g. if a participant leaves. No roster packet this
/// update means the caller passes the last known value, not a cancellation.
pub(crate) fn client_full_countdown(
    previous: Option<f32>,
    all_ready: bool,
    unified: bool,
    dt: f64,
) -> Option<f32> {
    // Legacy rooms may enter configuration on their local countdown fallback.
    let legacy_finish = !unified && previous.is_some_and(|s| countdown_locked(true, s, 0));
    if !all_ready && !legacy_finish {
        return None;
    }
    let remaining = previous.unwrap_or(crate::STEAM_READY_COUNTDOWN_SECS);
    Some((remaining - dt.clamp(0.0, 0.25) as f32).max(0.0))
}

pub(crate) fn editable_lobby(lobby: Option<u64>, host: bool, locked: bool) -> Option<u64> {
    lobby.filter(|_| host && !locked)
}

/// Cache for the current lobby only. A fallback is local display data, never
/// proof that the host has published rules or authorized a match start.
#[derive(Default)]
pub(crate) struct RoomRules {
    applied: Option<String>,
}

impl RoomRules {
    pub(crate) fn published(encoded: String) -> Self {
        Self {
            applied: Some(encoded),
        }
    }

    pub(crate) fn has_rules(&self) -> bool {
        self.applied.is_some()
    }

    #[cfg(feature = "unified-ffa")]
    pub(crate) fn applied(&self) -> Option<&str> {
        self.applied.as_deref()
    }

    pub(crate) fn join(&mut self, encoded: Option<String>, fallback: MatchConfig) -> MatchConfig {
        self.applied = None;
        encoded.and_then(|s| self.update(s)).unwrap_or(fallback)
    }

    pub(crate) fn update(&mut self, encoded: String) -> Option<MatchConfig> {
        if self.applied.as_ref() == Some(&encoded) {
            return None;
        }
        let cfg = MatchConfig::from_meta_string(&encoded)?;
        self.applied = Some(encoded);
        Some(cfg)
    }
}

#[derive(Default)]
pub(crate) struct RoomEdits {
    draft: Option<(u64, MatchConfig, RoomMeta)>,
}

impl RoomEdits {
    pub(crate) fn open(&mut self, hosted: Option<u64>, cfg: &MatchConfig, room: &RoomMeta) {
        self.draft = hosted.map(|id| (id, cfg.clone(), room.clone()));
    }

    pub(crate) fn view(&self, hosted: Option<u64>) -> Option<(&MatchConfig, &RoomMeta)> {
        let (id, cfg, room) = self.draft.as_ref()?;
        (Some(*id) == hosted).then_some((cfg, room))
    }

    pub(crate) fn edit(
        &mut self,
        hosted: Option<u64>,
    ) -> Option<(&mut MatchConfig, &mut RoomMeta)> {
        let (id, cfg, room) = self.draft.as_mut()?;
        (Some(*id) == hosted).then_some((cfg, room))
    }

    /// Consume even an invalidated draft. Closing a viewer must never restore an older snapshot.
    pub(crate) fn save(
        &mut self,
        hosted: Option<u64>,
        live: &mut MatchConfig,
        meta: &mut RoomMeta,
    ) -> bool {
        let Some((id, cfg, room)) = self.draft.take() else {
            return false;
        };
        if Some(id) != hosted {
            return false;
        }
        *live = cfg;
        *meta = room;
        true
    }

    pub(crate) fn discard(&mut self) {
        self.draft = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_seats_do_not_disappear_on_handoff() {
        assert_eq!(room_capacity(4, 3), 4);
        assert_eq!(room_capacity(4, 2), 4);
        assert_eq!(room_capacity(0, 3), 3);
        assert_eq!(room_capacity(0, 1), 2);
        assert_eq!(room_capacity(u32::MAX, 2), crate::STEAM_MAX_PLAYERS as usize);
    }

    #[test]
    fn host_can_cancel_unified_countdown_even_while_client_input_is_locked() {
        for remaining in [2.0, 1.83, 0.0] {
            assert!(countdown_locked(true, remaining, 0));
            let cancelled = client_full_countdown(Some(remaining), false, true, 0.01);
            assert_eq!(cancelled, None);
            assert!(!countdown_locked(cancelled.is_some(), cancelled.unwrap_or_default(), 0));
            assert_eq!(client_full_countdown(cancelled, true, true, 0.0), Some(crate::STEAM_READY_COUNTDOWN_SECS));
        }
    }

    #[test]
    fn lock_still_applies_while_ready_or_manual_and_legacy_can_finish() {
        assert_eq!(client_full_countdown(Some(1.5), true, true, 1.0), Some(1.25));
        assert_eq!(client_full_countdown(Some(0.0), true, true, 0.1), Some(0.0));
        assert!(countdown_locked(false, 0.0, 1700));
        assert!(!countdown_locked(false, 0.0, 0));
        assert_eq!(client_full_countdown(Some(0.125), false, false, 0.25), Some(0.0));
        assert_eq!(client_full_countdown(Some(3.0), false, false, 0.1), None);
    }

    #[test]
    fn countdown_lock_prevents_editing_and_publishing_even_for_the_host() {
        assert!(!countdown_locked(false, 0.0, 0));
        assert!(!countdown_locked(true, 2.01, 0));
        assert!(!countdown_locked(false, 0.0, 2001));
        assert!(countdown_locked(false, 0.0, 2000));
        let locked = countdown_locked(true, 2.0, 0);
        assert!(locked);
        let before = editable_lobby(Some(7), true, false);
        let during = editable_lobby(Some(7), true, locked);
        assert_eq!(before, Some(7));
        assert_eq!(during, None);
        assert_eq!(editable_lobby(Some(7), false, false), None);
        let mut edits = RoomEdits::default();
        let mut cfg = MatchConfig::default();
        let mut room = RoomMeta::default();
        edits.open(before, &cfg, &room);
        edits.edit(before).unwrap().0.starting_gold += 1;
        assert!(!edits.save(during, &mut cfg, &mut room));
        assert_eq!(cfg, MatchConfig::default());
        edits.open(during, &cfg, &room);
        assert!(edits.edit(during).is_none());
        // Cancelling the countdown doesn't make a previously read-only panel editable.
        assert!(edits.edit(before).is_none());
        assert!(!edits.save(before, &mut cfg, &mut room));
    }

    #[test]
    fn missing_or_invalid_first_read_cannot_import_previous_room_or_suppress_late_rules() {
        let old = MatchConfig {
            total_rounds: 5,
            first_round_time_secs: 70.0,
            ..MatchConfig::default()
        };
        let fallback = MatchConfig {
            starting_gold: 35,
            ..MatchConfig::default()
        };
        for first in [None, Some("truncated".to_owned())] {
            let mut rules = RoomRules::default();
            let wire = old.to_meta_string();
            assert_eq!(rules.join(Some(wire.clone()), MatchConfig::default()), old);
            assert_eq!(rules.join(first, fallback.clone()), fallback);
            assert!(rules.update("still-invalid".into()).is_none());
            // Even if the new room published exactly the previous room's
            // settings, they must replace the temporary local fallback.
            assert_eq!(rules.update(wire.clone()), Some(old.clone()));
            assert!(rules.update(wire).is_none());
        }
    }

    #[test]
    fn changed_rules_between_join_and_first_poll_are_not_mistaken_for_a_baseline() {
        let mut rules = RoomRules::default();
        let first = MatchConfig::default();
        let new = MatchConfig {
            total_rounds: 1,
            ..first.clone()
        };
        assert_eq!(rules.join(Some(first.to_meta_string()), new.clone()), first);
        assert_eq!(rules.update(new.to_meta_string()), Some(new.clone()));
        assert!(rules.update(new.to_meta_string()).is_none());
    }

    #[test]
    fn viewer_closing_after_host_change_preserves_new_opening_gold_and_timer() {
        for save in [false, true] {
            let mut edits = RoomEdits::default();
            let mut cfg = MatchConfig::default();
            let mut room = RoomMeta::default();
            edits.open(None, &cfg, &room);
            let updated = MatchConfig {
                starting_gold: 77,
                first_round_time_secs: 15.0,
                ..cfg.clone()
            };
            cfg = RoomRules::default()
                .update(updated.to_meta_string())
                .unwrap();
            room.name = "new".into();
            assert!(edits.view(None).is_none());
            assert!(edits.edit(None).is_none());
            if save {
                assert!(!edits.save(None, &mut cfg, &mut room));
            } else {
                edits.discard();
            }
            assert_eq!(room.name, "new");
            let (_, mut state) =
                crate::initial_steam_state(3, 123, cfg.game_mode, cfg.base_regen, cfg);
            state.begin_first_round_config();
            assert_eq!(state.learn_remaining, 15.0);
            assert!(state.profiles.iter().all(|p| p.gold == 77));
        }
    }

    #[test]
    fn host_edits_are_invisible_to_ready_check_until_saved_once() {
        let mut edits = RoomEdits::default();
        let mut cfg = MatchConfig::default();
        let mut room = RoomMeta::default();
        let published = cfg.to_meta_string();
        for save in [false, true] {
            edits.open(Some(7), &cfg, &room);
            let (draft, meta) = edits.edit(Some(7)).unwrap();
            draft.starting_gold += 1;
            meta.note = "draft".into();
            assert_eq!(edits.view(Some(7)).unwrap().1.note, "draft");
            assert_eq!(cfg.to_meta_string(), published);
            assert_eq!(room.note, "");
            if save {
                assert!(edits.save(Some(7), &mut cfg, &mut room));
                assert_ne!(cfg.to_meta_string(), published);
                assert_eq!(room.note, "draft");
            } else {
                edits.discard();
                assert_eq!(cfg.to_meta_string(), published);
                assert_eq!(room.note, "");
            }
            assert!(!edits.save(Some(7), &mut cfg, &mut room));
        }
    }

    #[test]
    fn promotion_demotion_and_room_switch_do_not_authorize_stale_edits() {
        let mut edits = RoomEdits::default();
        let mut cfg = MatchConfig::default();
        let mut room = RoomMeta::default();
        edits.open(None, &cfg, &room);
        assert!(edits.edit(Some(7)).is_none());
        assert!(!edits.save(Some(7), &mut cfg, &mut room));
        for other in [None, Some(8)] {
            edits.open(Some(7), &cfg, &room);
            edits.edit(Some(7)).unwrap().1.name = "stale".into();
            assert!(edits.view(other).is_none());
            assert!(edits.edit(other).is_none());
            assert!(!edits.save(other, &mut cfg, &mut room));
            assert!(!edits.save(Some(7), &mut cfg, &mut room));
            assert!(room.name.is_empty());
        }
    }
}
